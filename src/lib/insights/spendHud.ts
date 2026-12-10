import { invoke } from "../ipc/invoke";
import type { MaviSummary } from "../mavi/types";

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
  last_activity_ts: string;
  last_turn_context_tokens: number;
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
  today_input_tokens: number;
  today_output_tokens: number;
  today_cache_read_tokens: number;
  today_cache_creation_tokens: number;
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

export interface RunSpendSummary {
  session_ids: string[];
  model: string | null;
  pricing_source: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
  responses: number;
  cost_usd: number;
  cost_nano_usd: number;
  last_turn_context_tokens: number;
  session_cap_usd: number | null;
  session_tripped: boolean;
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

export interface RunSpendBadgeModel {
  totalTokens: number;
  costUsd: number;
  model: string | null;
  responses: number;
  contextPercent: number | null;
  contextWindowTokens: number | null;
  alertLevel: BudgetAlertLevel;
  alertReason: string | null;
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
  runSummary: async (repoPath: string, sessionIds: readonly string[]): Promise<RunSpendSummary> =>
    invoke<RunSpendSummary>("cmd_run_spend_summary", { repoPath, sessionIds: [...sessionIds] }),
  saveBreakers: async (config: SpendBreakerConfig): Promise<SpendBreakerConfig> =>
    invoke<SpendBreakerConfig>("cmd_spend_breakers_save", { config }),
};

/**
 * Picks the most recently active session from `sessions` using `last_activity_ts`
 * rather than relying on the cost-sorted array order.
 */
function pickLatestSession(sessions: readonly SessionSpendRow[]): SessionSpendRow | null {
  if (sessions.length === 0) return null;
  let latest = sessions[0];
  for (let i = 1; i < sessions.length; i += 1) {
    const candidate = sessions[i];
    if (candidate.last_activity_ts && candidate.last_activity_ts > latest.last_activity_ts) {
      latest = candidate;
    }
  }
  return latest;
}

/**
 * Projects a compact repo-wide live token / `$` spend / context-% HUD model
 * for `statusbar` and `terminal` views from:
 * - Backend `SpendSummary` (today-only tokens paired with `today_cost_usd` and
 *   the latest active session's turn context fill),
 * - Live Mavi session summaries (`maviStore.summaryOf(record)`).
 */
export function computeLiveSpendHud(input: {
  summary?: SpendSummary | null;
  maviSummaries?: readonly MaviSummary[];
  model?: string | null;
}): LiveSpendHudModel {
  const summary = input.summary ?? null;
  const maviSummaries = input.maviSummaries ?? [];

  const liveCostFromMavi = maviSummaries.reduce((acc, s) => {
    return acc + (Number.isFinite(s.cost_usd) ? s.cost_usd : 0);
  }, 0);

  const totalTokens = summary
    ? summary.today_input_tokens +
      summary.today_output_tokens +
      summary.today_cache_read_tokens +
      summary.today_cache_creation_tokens
    : 0;

  const summaryCost = summary ? summary.today_cost_usd : 0;
  const costUsd = Math.max(summaryCost, liveCostFromMavi);

  const latestSession = summary ? pickLatestSession(summary.sessions) : null;
  const activeModel =
    input.model ??
    maviSummaries.find((s) => s.phase !== "ended")?.model ??
    maviSummaries[0]?.model ??
    latestSession?.model ??
    null;
  const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;

  const contextTokens = latestSession ? latestSession.last_turn_context_tokens : 0;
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
    summary && maviSummaries.length > 0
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

/**
 * Projects a single-run spend badge model exclusively from `RunSpendSummary`,
 * never mixing repository daily totals or Mavi threads.
 */
export function computeRunSpendBadge(summary: RunSpendSummary | null): RunSpendBadgeModel {
  if (!summary) {
    return {
      totalTokens: 0,
      costUsd: 0,
      model: null,
      responses: 0,
      contextPercent: null,
      contextWindowTokens: null,
      alertLevel: "ok",
      alertReason: null,
    };
  }

  const totalTokens =
    summary.input_tokens +
    summary.output_tokens +
    summary.cache_read_tokens +
    summary.cache_creation_tokens;
  const costUsd = Number.isFinite(summary.cost_usd) && summary.cost_usd > 0 ? summary.cost_usd : 0;
  const contextWindowTokens =
    summary.model || summary.last_turn_context_tokens > 0
      ? inferContextWindowTokens(summary.model)
      : null;
  const contextPercent =
    contextWindowTokens && summary.last_turn_context_tokens > 0
      ? Math.min(100, Math.round((summary.last_turn_context_tokens / contextWindowTokens) * 100))
      : null;

  let alertLevel: BudgetAlertLevel = "ok";
  let alertReason: string | null = null;
  if (summary.session_tripped) {
    alertLevel = "tripped";
    alertReason =
      summary.session_cap_usd !== null
        ? `Session spend cap reached (${formatUsd(costUsd)} / ${formatUsd(summary.session_cap_usd)})`
        : "Session spend circuit breaker tripped";
  } else if (
    summary.session_cap_usd !== null &&
    summary.session_cap_usd > 0 &&
    costUsd >= summary.session_cap_usd * 0.8
  ) {
    alertLevel = "warn";
    alertReason = `Run spend at ${Math.round((costUsd / summary.session_cap_usd) * 100)}% of ${formatUsd(summary.session_cap_usd)} session cap`;
  } else if (contextPercent !== null && contextPercent >= 85) {
    alertLevel = "warn";
    alertReason = `Context window ${contextPercent}% full`;
  }

  return {
    totalTokens,
    costUsd,
    model: summary.model,
    responses: summary.responses,
    contextPercent,
    contextWindowTokens,
    alertLevel,
    alertReason,
  };
}
