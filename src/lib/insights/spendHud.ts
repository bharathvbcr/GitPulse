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
  /** Whether a reached cap stops agents. It does nothing while `enabled` is off. */
  enforce: boolean;
}

/** The saved caps, and what is wrong with the file they came from. */
export interface SpendBreakerSettings {
  config: SpendBreakerConfig;
  problem?: string;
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
  /** The saved caps alone: needs no repository and no readable ledger. */
  breakers: async (): Promise<SpendBreakerSettings> =>
    invoke<SpendBreakerSettings>("cmd_spend_breakers_get"),
  saveBreakers: async (config: SpendBreakerConfig): Promise<SpendBreakerConfig> =>
    invoke<SpendBreakerConfig>("cmd_spend_breakers_save", { config }),
};

/** How often usage is read again while the caps stop agents. */
export const SPEND_CATCH_UP_MS = 60_000;

/**
 * Every minute, reads the usage agents have added in `repoPath` and then calls
 * `refresh`, until the returned function is called. The caps are judged on
 * recorded usage, so this runs only while they stop agents, and goes on while
 * the window is hidden, because agents do too.
 */
export function startSpendCatchUp(repoPath: string, refresh: () => void): () => void {
  let running = false;
  const timer = setInterval(() => {
    if (running) return;
    running = true;
    void invoke("cmd_catch_up", { repoPath })
      // What was recorded before a failed pass still counts.
      .catch(() => {})
      .finally(() => {
        running = false;
        refresh();
      });
  }, SPEND_CATCH_UP_MS);
  return () => clearInterval(timer);
}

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
 * The session whose newest usage row is the most recent. `summary.sessions` is
 * sorted by cost, so its first row is the costliest session, not the latest.
 * Rows with no timestamp (an older backend) leave the first row standing.
 */
function pickLatestSession(sessions: readonly SessionSpendRow[]): SessionSpendRow | null {
  if (sessions.length === 0) return null;
  let best = sessions[0];
  let bestTs = best.last_activity_ts ?? "";
  for (let i = 1; i < sessions.length; i++) {
    const ts = sessions[i].last_activity_ts ?? "";
    if (ts && (!bestTs || ts > bestTs)) {
      best = sessions[i];
      bestTs = ts;
    }
  }
  return best;
}

/** What the context window held on the session's latest turn, not its lifetime total. */
function sessionContextTokens(session: SessionSpendRow): number {
  if (typeof session.last_turn_context_tokens === "number" && Number.isFinite(session.last_turn_context_tokens)) {
    return session.last_turn_context_tokens;
  }
  return session.input_tokens + session.cache_read_tokens + session.cache_creation_tokens;
}

function runContextTokens(runTokens: TokenTotals | null): number {
  if (!runTokens) return 0;
  if (typeof runTokens.lastTurnContextTokens === "number" && Number.isFinite(runTokens.lastTurnContextTokens)) {
    return runTokens.lastTurnContextTokens;
  }
  return runTokens.input + runTokens.cacheRead + runTokens.cacheCreation;
}

function contextPercentOf(contextTokens: number, contextWindowTokens: number | null): number | null {
  return contextWindowTokens && contextTokens > 0
    ? Math.min(100, Math.round((contextTokens / contextWindowTokens) * 100))
    : null;
}

/**
 * The `run` variant: one run's own figures. Only the summary's sessions named
 * by `sessionIds` count, so the repository's totals and unrelated sessions
 * stay out; with no matching row yet, the run's own ledger tokens stand in.
 */
function computeRunSpendHud(input: {
  sessionIds?: readonly string[];
  summary: SpendSummary | null;
  runTokens: TokenTotals | null;
  model?: string | null;
}): LiveSpendHudModel {
  const { summary, runTokens } = input;
  const ids = new Set((input.sessionIds ?? []).map((id) => id.trim()).filter((id) => id.length > 0));
  const matched = summary && ids.size > 0 ? summary.sessions.filter((s) => ids.has(s.session_id.trim())) : [];
  const hasMatch = matched.length > 0;
  const latestSession = pickLatestSession(matched);
  const activeModel = input.model ?? latestSession?.model ?? null;

  const totalTokens = hasMatch
    ? matched.reduce(
        (acc, s) => acc + s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_creation_tokens,
        0,
      )
    : (runTokens?.total ?? 0);
  const costUsd = hasMatch
    ? matched.reduce((acc, s) => acc + (Number.isFinite(s.cost_usd) ? s.cost_usd : 0), 0)
    : runTokens && runTokens.total > 0
      ? estimateUsdFromTokens(runTokens)
      : 0;

  const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;
  const contextPercent = contextPercentOf(
    latestSession ? sessionContextTokens(latestSession) : runContextTokens(runTokens),
    contextWindowTokens,
  );

  const sessionTripped =
    matched.some((s) => s.tripped) ||
    (summary?.breaker_status.tripped_sessions.some((id) => ids.has(id.trim())) ?? false);

  let alertLevel: BudgetAlertLevel = "ok";
  let alertReason: string | null = null;
  if (sessionTripped) {
    alertLevel = "tripped";
    alertReason = summary?.breakers.session_cap_usd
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
    source: hasMatch ? "backend" : "live_sessions",
  };
}

/**
 * Projects a compact live token / `$` spend / context-% HUD model from:
 * - Backend `SpendSummary` (when available from `author-w2-primary`),
 * - Live Mavi session summaries (`maviStore.summaryOf(record)`),
 * - Optional active `RunTimeline` token totals (e.g. in `RunActivity.svelte`).
 *
 * The `statusbar` and `terminal` variants show today's tokens beside today's
 * cost and the latest-turn context of the most recently active session. The
 * `run` variant is scoped to `sessionIds` (see `computeRunSpendHud`).
 */
export function computeLiveSpendHud(input: {
  variant?: SpendHudVariant;
  sessionIds?: readonly string[];
  summary?: SpendSummary | null;
  maviSummaries?: readonly MaviSummary[];
  runTokens?: TokenTotals | null;
  model?: string | null;
}): LiveSpendHudModel {
  const summary = input.summary ?? null;
  const maviSummaries = input.maviSummaries ?? [];
  const runTokens = input.runTokens ?? null;

  if (input.variant === "run") {
    return computeRunSpendHud({ sessionIds: input.sessionIds, summary, runTokens, model: input.model });
  }

  const liveCostFromMavi = maviSummaries.reduce((acc, s) => {
    return acc + (Number.isFinite(s.cost_usd) ? s.cost_usd : 0);
  }, 0);

  // The cost shown is today's, so the tokens beside it are today's too. A
  // summary with no day counts (an older backend) falls back to the month's.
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

  const estimatedRunUsd =
    runTokens && runTokens.total > 0 ? estimateUsdFromTokens(runTokens) : 0;
  const summaryCost = summary ? summary.today_cost_usd : 0;
  const costUsd = Math.max(summaryCost, liveCostFromMavi, estimatedRunUsd);

  const latestSession = summary ? pickLatestSession(summary.sessions) : null;
  const activeModel =
    input.model ??
    maviSummaries.find((s) => s.phase !== "ended")?.model ??
    maviSummaries[0]?.model ??
    latestSession?.model ??
    null;
  const contextWindowTokens = activeModel || totalTokens > 0 ? inferContextWindowTokens(activeModel) : null;

  // Context fill is the latest turn of the most recently active session, or
  // of the run's own tokens when no session row is available.
  const contextPercent = contextPercentOf(
    latestSession ? sessionContextTokens(latestSession) : runContextTokens(runTokens),
    contextWindowTokens,
  );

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
