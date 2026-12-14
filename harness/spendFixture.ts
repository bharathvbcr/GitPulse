import type { SpendSummary } from "../src/lib/insights/spendHud";

/**
 * What `cmd_spend_summary` returns for a repository whose ledger holds no
 * `session.usage` events this month: no sessions, zero cost, the shipped
 * default circuit breakers armed and not tripped, and the bundled pricing
 * catalog (no models.dev cache in the config directory). The status bar,
 * terminal dock and run activity all mount the spend HUD, so any harness that
 * renders one of them reads this on mount. It is typed against the client so
 * a field the backend adds or renames fails the type check here rather than
 * drifting silently.
 */
export function spendSummaryFixture(repoPath: string, periodYm = "2026-12"): SpendSummary {
  return {
    repo_path: repoPath,
    period_ym: periodYm,
    pricing_source: "models.dev_baseline",
    today_cost_usd: 0,
    today_cost_nano_usd: 0,
    month_cost_usd: 0,
    month_cost_nano_usd: 0,
    today_input_tokens: 0,
    today_output_tokens: 0,
    today_cache_read_tokens: 0,
    today_cache_creation_tokens: 0,
    month_input_tokens: 0,
    month_output_tokens: 0,
    month_cache_read_tokens: 0,
    month_cache_creation_tokens: 0,
    total_input_tokens: 0,
    total_output_tokens: 0,
    total_cache_read_tokens: 0,
    total_cache_creation_tokens: 0,
    sessions: [],
    worktrees: [],
    breakers: { enabled: true, daily_cap_usd: 25, session_cap_usd: 5 },
    breaker_status: { armed: true, tripped: false, daily_tripped: false, tripped_sessions: [] },
  };
}
