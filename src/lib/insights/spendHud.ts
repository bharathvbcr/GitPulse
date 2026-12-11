import { invoke } from "../ipc/invoke";
import type { MaviSummary } from "../mavi/types";
import type { TokenTotals } from "../ledger/runTimeline";
import {
  browserAdaptiveHost,
  createAdaptiveTimer,
  type AdaptiveHost,
} from "../runtime/adaptiveTimer";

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
  last_activity_ts?: string;
  last_turn_context_tokens?: number;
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
  today_input_tokens?: number;
  today_output_tokens?: number;
  today_cache_read_tokens?: number;
  today_cache_creation_tokens?: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cache_read_tokens: number;
  total_cache_creation_tokens: number;
  sessions: SessionSpendRow[];
  breakers: SpendBreakerConfig;
  breaker_status: SpendBreakerStatus;
}

export type SpendHudVariant = "statusbar" | "terminal" | "run";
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

export interface SpendPollingOptions {
  enabled: boolean;
  intervalMs?: number;
  onRefresh: () => void;
  isHidden?: () => boolean;
  addVisibilityListener?: (cb: () => void) => () => void;
}

/**
 * Starts bounded periodic spend refreshes via `createAdaptiveTimer` so the
 * timer stretches under load and stops while the window is hidden. Returns a
 * cleanup function that cancels the timer and foreground listeners. No-ops
 * when `enabled` is false.
 */
export function startSpendPolling(options: SpendPollingOptions): () => void {
  if (!options.enabled) return () => {};
  const intervalMs = Math.max(1_000, options.intervalMs ?? 10_000);

  options.onRefresh();

  let host: AdaptiveHost | null;
  if (options.isHidden || options.addVisibilityListener) {
    const isHidden = options.isHidden ?? (() => false);
    const removers = new Map<() => void, () => void>();
    host = {
      setTimeout: (handler, ms) => globalThis.setTimeout(handler, ms),
      clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
      addEventListener: (type, listener) => {
        if (type !== "visibilitychange" || !options.addVisibilityListener) return;
        removers.set(listener, options.addVisibilityListener(listener));
      },
      removeEventListener: (type, listener) => {
        if (type !== "visibilitychange") return;
        removers.get(listener)?.();
        removers.delete(listener);
      },
      isHidden,
    };
  } else {
    host = browserAdaptiveHost();
  }

  return createAdaptiveTimer(options.onRefresh, intervalMs, host);
}

export const spendApi = {
  summary: async (repoPath: string): Promise<SpendSummary> =>
    invoke<SpendSummary>("cmd_spend_summary", { repoPath }),
  saveBreakers: async (config: SpendBreakerConfig): Promise<SpendBreakerConfig> =>
    invoke<SpendBreakerConfig>("cmd_spend_breakers_save", { config }),
};

interface FallbackPricingRates {
  inputPerM: number;
  outputPerM: number;
  cacheReadPerM: number;
  cacheCreatePerM: number;
}

const SONNET_RATES: FallbackPricingRates = {
  inputPerM: 3,
  outputPerM: 15,
  cacheReadPerM: 0.3,
  cacheCreatePerM: 3.75,
};

function resolveFallbackPricingRates(model: string | null | undefined): FallbackPricingRates {
  const m = (model ?? "").trim().toLowerCase();
  if (!m) return SONNET_RATES;
  if (m.includes("opus")) {
    return { inputPerM: 15, outputPerM: 75, cacheReadPerM: 1.5, cacheCreatePerM: 18.75 };
  }
  if (m.includes("haiku")) {
    return { inputPerM: 0.8, outputPerM: 4, cacheReadPerM: 0.08, cacheCreatePerM: 1.0 };
  }
  if (m.includes("sonnet")) {
    return SONNET_RATES;
  }
  if (m.includes("gpt-4o-mini")) {
    return { inputPerM: 0.15, outputPerM: 0.6, cacheReadPerM: 0.075, cacheCreatePerM: 0.15 };
  }
  if (m.includes("gpt-4.1-mini")) {
    return { inputPerM: 0.4, outputPerM: 1.6, cacheReadPerM: 0.1, cacheCreatePerM: 0.4 };
  }
  if (m.includes("gpt-4o")) {
    return { inputPerM: 2.5, outputPerM: 10, cacheReadPerM: 1.25, cacheCreatePerM: 2.5 };
  }
  if (m.includes("gpt-5") || m.includes("gpt-4.1") || m.startsWith("o3")) {
    return { inputPerM: 2, outputPerM: 8, cacheReadPerM: 0.5, cacheCreatePerM: 2 };
  }
  if (m.includes("o4-mini")) {
    return { inputPerM: 1.1, outputPerM: 4.4, cacheReadPerM: 0.275, cacheCreatePerM: 1.1 };
  }
  if (m.includes("codex")) {
    return { inputPerM: 1.5, outputPerM: 6, cacheReadPerM: 0.375, cacheCreatePerM: 1.5 };
  }
  if (m.includes("gemini") && m.includes("flash")) {
    return { inputPerM: 0.15, outputPerM: 0.6, cacheReadPerM: 0.0375, cacheCreatePerM: 0.15 };
  }
  if (m.includes("gemini")) {
    return { inputPerM: 1.25, outputPerM: 10, cacheReadPerM: 0.31, cacheCreatePerM: 1.25 };
  }
  return SONNET_RATES;
}

/**
 * Estimates USD cost from token totals when no backend `SessionSpendRow` exists yet.
 * Uses model-aware baseline rates matching `spend.rs`, falling back to Sonnet-class rates.
 */
export function estimateUsdFromTokens(
  tokens: Pick<TokenTotals, "input" | "output" | "cacheRead" | "cacheCreation">,
  model?: string | null,
): number {
  const rates = resolveFallbackPricingRates(model);
  return (
    (tokens.input * rates.inputPerM +
      tokens.output * rates.outputPerM +
      tokens.cacheRead * rates.cacheReadPerM +
      tokens.cacheCreation * rates.cacheCreatePerM) /
    1_000_000
  );
}

function pickLatestSession(sessions: readonly SessionSpendRow[]): SessionSpendRow | null {
  if (sessions.length === 0) return null;
  let best = sessions[0];
  let bestTs = best.last_activity_ts ?? "";
  for (let i = 1; i < sessions.length; i++) {
    const candidate = sessions[i];
    const ts = candidate.last_activity_ts ?? "";
    if (ts && (!bestTs || ts > bestTs)) {
      best = candidate;
      bestTs = ts;
    }
  }
  return best;
}

function sessionContextTokens(session: SessionSpendRow): number {
  if (typeof session.last_turn_context_tokens === "number" && Number.isFinite(session.last_turn_context_tokens)) {
    return session.last_turn_context_tokens;
  }
  return session.input_tokens + session.cache_read_tokens + session.cache_creation_tokens;
}

function runFallbackContextTokens(runTokens: TokenTotals | null): number {
  if (!runTokens) return 0;
  if (typeof runTokens.lastTurnContextTokens === "number" && Number.isFinite(runTokens.lastTurnContextTokens)) {
    return runTokens.lastTurnContextTokens;
  }
  return runTokens.input + runTokens.cacheRead + runTokens.cacheCreation;
}

/**
 * Projects a compact live token / `$` spend / context-% HUD model scoped by HUD variant:
 * - `"run"`: strictly filters `summary.sessions` to `sessionIds`, excluding repo-wide
 *   daily totals and unrelated Mavi threads; falls back to `runTokens` with model-aware
 *   pricing only when no matching backend session row exists yet.
 * - `"statusbar"` / `"terminal"`: pairs today-only token counts with `today_cost_usd`,
 *   deduplicates Mavi threads already present in `summary.sessions`, and computes context
 *   fill from the latest-turn tokens of the most recently active session.
 */
export function computeLiveSpendHud(input: {
  variant?: SpendHudVariant;
  sessionIds?: readonly string[];
  summary?: SpendSummary | null;
  maviSummaries?: readonly MaviSummary[];
  runTokens?: TokenTotals | null;
  model?: string | null;
}): LiveSpendHudModel {
  const variant: SpendHudVariant = input.variant ?? "statusbar";
  const summary = input.summary ?? null;
  const maviSummaries = input.maviSummaries ?? [];
  const runTokens = input.runTokens ?? null;

  if (variant === "run") {
    const allowedIds = new Set(
      (input.sessionIds ?? []).map((id) => id.trim()).filter((id) => id.length > 0),
    );
    const matchedSessions =
      summary && allowedIds.size > 0
        ? summary.sessions.filter((s) => allowedIds.has(s.session_id.trim()))
        : [];

    const hasBackendMatch = matchedSessions.length > 0;
    const latestSession = pickLatestSession(matchedSessions);
    const activeModel = input.model ?? latestSession?.model ?? null;

    const totalTokens = hasBackendMatch
      ? matchedSessions.reduce(
          (acc, s) =>
            acc + s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_creation_tokens,
          0,
        )
      : runTokens
        ? runTokens.total
        : 0;

    const costUsd = hasBackendMatch
      ? matchedSessions.reduce((acc, s) => acc + (Number.isFinite(s.cost_usd) ? s.cost_usd : 0), 0)
      : runTokens && runTokens.total > 0
        ? estimateUsdFromTokens(runTokens, activeModel)
        : 0;

    const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;
    const contextTokens = latestSession
      ? sessionContextTokens(latestSession)
      : runFallbackContextTokens(runTokens);
    const contextPercent =
      contextWindowTokens && contextTokens > 0
        ? Math.min(100, Math.round((contextTokens / contextWindowTokens) * 100))
        : null;

    const matchedSessionTripped =
      matchedSessions.some((s) => s.tripped) ||
      (summary?.breaker_status.tripped_sessions.some((id) => allowedIds.has(id.trim())) ?? false);

    let alertLevel: BudgetAlertLevel = "ok";
    let alertReason: string | null = null;
    if (matchedSessionTripped) {
      alertLevel = "tripped";
      alertReason =
        summary?.breakers.session_cap_usd
          ? `Session spend cap reached (${formatUsd(costUsd)} / ${formatUsd(summary.breakers.session_cap_usd)})`
          : (summary?.breaker_status.reason ?? "Session spend circuit breaker tripped");
    } else if (summary?.breaker_status.daily_tripped) {
      alertLevel = "tripped";
      alertReason = summary.breaker_status.reason ?? "Daily spend circuit breaker tripped";
    } else if (
      summary?.breakers.enabled &&
      summary.breakers.session_cap_usd &&
      costUsd >= summary.breakers.session_cap_usd * 0.8
    ) {
      alertLevel = "warn";
      alertReason = `Session spend at ${Math.round((costUsd / summary.breakers.session_cap_usd) * 100)}% of ${formatUsd(summary.breakers.session_cap_usd)} cap`;
    } else if (contextPercent !== null && contextPercent >= 85) {
      alertLevel = "warn";
      alertReason = `Context window ${contextPercent}% full`;
    }

    return {
      totalTokens,
      costUsd,
      contextPercent,
      contextWindowTokens,
      alertLevel,
      alertReason,
      source: hasBackendMatch ? "backend" : "live_sessions",
    };
  }

  const backendSessionIds = new Set(
    (summary?.sessions ?? []).map((s) => s.session_id.trim()).filter((id) => id.length > 0),
  );
  const uncountedMavi = maviSummaries.filter((m) => {
    if (backendSessionIds.has(m.id.trim())) return false;
    if (m.conversation_id && backendSessionIds.has(m.conversation_id.trim())) return false;
    return true;
  });

  const liveCostFromMavi = uncountedMavi.reduce((acc, s) => {
    return acc + (Number.isFinite(s.cost_usd) && s.cost_usd > 0 ? s.cost_usd : 0);
  }, 0);

  const hasTodayTokens =
    summary !== null &&
    (summary.today_input_tokens !== undefined ||
      summary.today_output_tokens !== undefined ||
      summary.today_cache_read_tokens !== undefined ||
      summary.today_cache_creation_tokens !== undefined);

  const summaryTokens = summary
    ? hasTodayTokens
      ? (summary.today_input_tokens ?? 0) +
        (summary.today_output_tokens ?? 0) +
        (summary.today_cache_read_tokens ?? 0) +
        (summary.today_cache_creation_tokens ?? 0)
      : summary.total_input_tokens +
        summary.total_output_tokens +
        summary.total_cache_read_tokens +
        summary.total_cache_creation_tokens
    : 0;
  const runTokenTotal = runTokens ? runTokens.total : 0;
  const totalTokens = Math.max(summaryTokens, runTokenTotal);

  const latestSession = summary ? pickLatestSession(summary.sessions) : null;
  const activeModel =
    input.model ??
    maviSummaries.find((s) => s.phase !== "ended")?.model ??
    maviSummaries[0]?.model ??
    latestSession?.model ??
    null;

  const estimatedRunUsd =
    runTokens && runTokens.total > 0 ? estimateUsdFromTokens(runTokens, activeModel) : 0;
  const summaryCost = summary ? summary.today_cost_usd : 0;
  const costUsd = Math.max(summaryCost + liveCostFromMavi, estimatedRunUsd);

  const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;
  const contextTokens = latestSession
    ? sessionContextTokens(latestSession)
    : runFallbackContextTokens(runTokens);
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
    summary && (uncountedMavi.length > 0 || runTokens)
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
