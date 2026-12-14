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
  last_turn_prompt_tokens: number;
  cost_usd: number;
  cost_nano_usd: number;
  tripped: boolean;
}

export interface WorktreeSpendRow {
  worktree_path: string;
  model: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
  cost_usd: number;
  cost_nano_usd: number;
  responses: number;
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
  today_input_tokens: number;
  today_output_tokens: number;
  today_cache_read_tokens: number;
  today_cache_creation_tokens: number;
  month_input_tokens: number;
  month_output_tokens: number;
  month_cache_read_tokens: number;
  month_cache_creation_tokens: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cache_read_tokens: number;
  total_cache_creation_tokens: number;
  sessions: SessionSpendRow[];
  worktrees: WorktreeSpendRow[];
  breakers: SpendBreakerConfig;
  breaker_status: SpendBreakerStatus;
}

export interface PricingCatalogRefreshResult {
  pricing_source: string;
  model_count: number;
  updated_at_ms: number;
}

export type SpendScope = "today" | "month" | "run";
export type BudgetAlertLevel = "ok" | "warn" | "tripped";

export interface LiveSpendHudModel {
  scope: SpendScope;
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  costUsd: number;
  activeModel: string | null;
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
  refreshPricing: async (sourceUrl?: string | null): Promise<PricingCatalogRefreshResult> =>
    invoke<PricingCatalogRefreshResult>("cmd_spend_pricing_refresh", {
      sourceUrl: sourceUrl ?? null,
    }),
};

/**
 * Projects a compact live token / `$` spend / single-turn context-% HUD model
 * for the requested scope (`today`, `month`, or `run`) without mixing daily
 * and monthly scopes or estimating USD from hardcoded fallback rates.
 */
export function computeLiveSpendHud(input: {
  summary?: SpendSummary | null;
  maviSummaries?: readonly MaviSummary[];
  runTokens?: TokenTotals | null;
  model?: string | null;
  scope?: SpendScope;
}): LiveSpendHudModel {
  const summary = input.summary ?? null;
  const maviSummaries = input.maviSummaries ?? [];
  const runTokens = input.runTokens ?? null;
  const scope: SpendScope = input.scope ?? (runTokens && !summary ? "run" : "today");

  const liveCostFromMavi = maviSummaries.reduce((acc, s) => {
    return acc + (Number.isFinite(s.cost_usd) ? s.cost_usd : 0);
  }, 0);

  let inputTokens = 0;
  let outputTokens = 0;
  let cacheReadTokens = 0;
  let cacheCreationTokens = 0;
  let totalTokens = 0;
  let costUsd = 0;

  if (scope === "today") {
    if (summary) {
      inputTokens = summary.today_input_tokens;
      outputTokens = summary.today_output_tokens;
      cacheReadTokens = summary.today_cache_read_tokens;
      cacheCreationTokens = summary.today_cache_creation_tokens;
      totalTokens = inputTokens + outputTokens + cacheReadTokens + cacheCreationTokens;
      costUsd = summary.today_cost_usd;
    } else {
      costUsd = liveCostFromMavi;
    }
  } else if (scope === "month") {
    if (summary) {
      inputTokens = summary.month_input_tokens;
      outputTokens = summary.month_output_tokens;
      cacheReadTokens = summary.month_cache_read_tokens;
      cacheCreationTokens = summary.month_cache_creation_tokens;
      totalTokens = inputTokens + outputTokens + cacheReadTokens + cacheCreationTokens;
      costUsd = summary.month_cost_usd;
    } else {
      costUsd = liveCostFromMavi;
    }
  } else {
    inputTokens = runTokens?.input ?? 0;
    outputTokens = runTokens?.output ?? 0;
    cacheReadTokens = runTokens?.cacheRead ?? 0;
    cacheCreationTokens = runTokens?.cacheCreation ?? 0;
    totalTokens = runTokens ? runTokens.total : 0;
    costUsd = liveCostFromMavi;
  }

  const activeModel =
    input.model ??
    maviSummaries.find((s) => s.phase !== "ended")?.model ??
    maviSummaries[0]?.model ??
    summary?.sessions[0]?.model ??
    null;
  const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;

  // Single-turn prompt fill: prefer backend per-session `last_turn_prompt_tokens`
  // so multi-turn cumulative totals never saturate context fill to 100%.
  const latestSession = summary?.sessions[0];
  let contextTokens = 0;
  if (scope === "run" && runTokens) {
    contextTokens =
      latestSession && latestSession.last_turn_prompt_tokens > 0
        ? latestSession.last_turn_prompt_tokens
        : runTokens.input + runTokens.cacheRead + runTokens.cacheCreation;
  } else if (latestSession && latestSession.last_turn_prompt_tokens > 0) {
    contextTokens = latestSession.last_turn_prompt_tokens;
  } else if (runTokens) {
    contextTokens = runTokens.input + runTokens.cacheRead + runTokens.cacheCreation;
  }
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
    summary.today_cost_usd >= summary.breakers.daily_cap_usd * 0.8
  ) {
    alertLevel = "warn";
    alertReason = `Daily spend at ${Math.round((summary.today_cost_usd / summary.breakers.daily_cap_usd) * 100)}% of ${formatUsd(summary.breakers.daily_cap_usd)} cap`;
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
    scope,
    totalTokens,
    inputTokens,
    outputTokens,
    cacheReadTokens,
    cacheCreationTokens,
    costUsd,
    activeModel,
    contextPercent,
    contextWindowTokens,
    alertLevel,
    alertReason,
    source,
  };
}
