import { invoke } from "../ipc/invoke";
import type { MaviSummary } from "../mavi/types";
import type { TokenTotals } from "../ledger/runTimeline";

export interface SpendBreakerConfig {
  enabled: boolean;
  daily_cap_usd: number | null;
  session_cap_usd: number | null;
  daily_override_until_utc?: string;
  waived_sessions?: string[];
}

export const SPEND_BREAKER_MAX_USD = 100_000;

export const SPEND_BREAKER_DEFAULTS: SpendBreakerConfig = {
  enabled: true,
  daily_cap_usd: 25,
  session_cap_usd: 5,
  waived_sessions: [],
};

export const SPEND_BREAKERS_UPDATED_EVENT = "waylode:spend-breakers-updated";

export const SPEND_BREAKERS_SETTING_ID = "spend-breakers";

/** Opens Settings directly to the Spend Breakers card in the Agents section. */
export function openSpendBreakersSettings(): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent("waylode:open-settings", {
      detail: { section: "agents", setting: SPEND_BREAKERS_SETTING_ID },
    }),
  );
}

/**
 * Validates a USD cap input string using the same bounds as Rust's
 * `validate_breaker_config` (blank = unbounded, otherwise finite and in `(0, $100,000]`).
 */
export function validateSpendCapInput(
  raw: string | number | null | undefined,
  label: string,
): { value: number | null; error: string | null } {
  if (raw === null || raw === undefined) {
    return { value: null, error: null };
  }
  const trimmed = String(raw).trim();
  if (trimmed.length === 0) {
    return { value: null, error: null };
  }
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed <= 0 || parsed > SPEND_BREAKER_MAX_USD) {
    return {
      value: null,
      error: `${label} must be greater than $0.00 and at most $${SPEND_BREAKER_MAX_USD}.`,
    };
  }
  return { value: parsed, error: null };
}

/** Returns true when `daily_override_until_utc` is a valid ISO timestamp strictly after `nowMs`. */
export function isDailyOverrideActive(
  config: Pick<SpendBreakerConfig, "daily_override_until_utc"> | null | undefined,
  nowMs: number = Date.now(),
): boolean {
  const raw = config?.daily_override_until_utc?.trim();
  if (!raw) return false;
  const untilMs = Date.parse(raw);
  return Number.isFinite(untilMs) && untilMs > nowMs;
}

/**
 * Returns milliseconds until `daily_override_until_utc` expires (plus a small buffer),
 * or `null` when no active future daily override is set.
 */
export function nextDailyOverrideExpiryDelayMs(
  config: Pick<SpendBreakerConfig, "daily_override_until_utc"> | null | undefined,
  nowMs: number = Date.now(),
): number | null {
  const raw = config?.daily_override_until_utc?.trim();
  if (!raw) return null;
  const untilMs = Date.parse(raw);
  if (!Number.isFinite(untilMs) || untilMs <= nowMs) return null;
  return Math.min(Math.max(1, untilMs - nowMs + 250), 2_147_483_647);
}

/**
 * Computes a future UTC ISO-8601 expiry timestamp for a daily cap snooze:
 * - `"1h"`: one hour from `nowMs`
 * - `"utc_day"`: next UTC midnight (`00:00:00.000Z`), i.e. rest of the current UTC day
 */
export function computeDailySnoozeUntilUtc(
  mode: "1h" | "utc_day",
  nowMs: number = Date.now(),
): string {
  if (mode === "1h") {
    return new Date(nowMs + 3_600_000).toISOString();
  }
  const now = new Date(nowMs);
  const nextUtcMidnight = Date.UTC(
    now.getUTCFullYear(),
    now.getUTCMonth(),
    now.getUTCDate() + 1,
    0,
    0,
    0,
    0,
  );
  return new Date(nextUtcMidnight).toISOString();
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

export const spendApi = {
  summary: async (repoPath: string): Promise<SpendSummary> =>
    invoke<SpendSummary>("cmd_spend_summary", { repoPath }),
  saveBreakers: async (config: SpendBreakerConfig): Promise<SpendBreakerConfig> =>
    invoke<SpendBreakerConfig>("cmd_spend_breakers_save", { config }),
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
  nowMs?: number;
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
    !isDailyOverrideActive(summary.breakers, input.nowMs) &&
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
