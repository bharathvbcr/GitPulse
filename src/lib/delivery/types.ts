export type DeliveryWindowDays = 7 | 30 | 90 | 180 | 365;
export type DeliveryActorFilter = "all" | "agent" | "human";

export const DELIVERY_WINDOWS: readonly DeliveryWindowDays[] = [7, 30, 90, 180, 365];

export interface DurationBuckets {
  lt_1h: number;
  h1_to_4h: number;
  h4_to_24h: number;
  d1_to_3d: number;
  d3_to_7d: number;
  gt_7d: number;
}

export interface WeeklyTaskBucket {
  week_start: string;
  created: number;
  completed: number;
  cumulative_created: number;
  cumulative_completed: number;
  open_backlog: number;
}

export interface TaskDeliveryMetrics {
  completed_count: number;
  open_count: number;
  cycle_time_sample_count: number;
  median_cycle_time_hours: number | null;
  p90_cycle_time_hours: number | null;
  cycle_time_buckets: DurationBuckets;
  weekly_throughput: WeeklyTaskBucket[];
}

export interface WeeklyPrBucket {
  week_start: string;
  merged: number;
  closed_unmerged: number;
}

export interface PrDeliveryMetrics {
  merged_count: number;
  closed_unmerged_count: number;
  open_count: number;
  review_sample_count: number;
  merge_sample_count: number;
  median_time_to_first_review_hours: number | null;
  p90_time_to_first_review_hours: number | null;
  median_time_to_merge_hours: number | null;
  p90_time_to_merge_hours: number | null;
  review_buckets: DurationBuckets;
  merge_buckets: DurationBuckets;
  weekly_merged: WeeklyPrBucket[];
}

export interface ActorOutcomeBreakdown {
  actor_kind: string;
  completed_tasks: number;
  median_cycle_time_hours: number | null;
  verified_tasks: number;
  first_pass_verified_tasks: number;
  first_pass_verification_rate_pct: number | null;
  rework_evaluated_tasks: number;
  rework_tasks: number;
  rework_rate_pct: number | null;
}

export interface OutcomeMetrics {
  verified_tasks: number;
  first_pass_verified_tasks: number;
  first_pass_verification_rate_pct: number | null;
  rework_evaluated_tasks: number;
  reopened_tasks: number;
  repeated_run_tasks: number;
  rework_tasks: number;
  rework_rate_pct: number | null;
  by_actor: ActorOutcomeBreakdown[];
}

export interface AgentEfficiencyRow {
  agent_kind: string;
  completed_tasks: number;
  verified_tasks: number;
  first_pass_rate_pct: number | null;
  rework_rate_pct: number | null;
  total_cost_usd: number;
  total_cost_nano_usd: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_tokens: number;
  cost_per_completed_task_usd: number | null;
}

export interface CostEfficiencyMetrics {
  total_cost_usd: number;
  total_cost_nano_usd: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_tokens: number;
  cost_per_completed_task_usd: number | null;
  tokens_per_completed_task: number | null;
  cost_per_merged_pr_usd: number | null;
  tokens_per_merged_pr: number | null;
  by_agent: AgentEfficiencyRow[];
}

export interface DeliveryCompleteness {
  workbench_available: boolean;
  ledger_available: boolean;
  pr_history_available: boolean;
  spend_available: boolean;
  truncated: boolean;
  caveats: string[];
}

export interface LocalDeliveryReport {
  window_days: number;
  window_start_utc: string;
  window_end_utc: string;
  actor_filter: string;
  repo_paths: string[];
  measured_at_utc: string;
  tasks: TaskDeliveryMetrics;
  pull_requests: PrDeliveryMetrics;
  outcomes: OutcomeMetrics;
  efficiency: CostEfficiencyMetrics;
  completeness: DeliveryCompleteness;
}

export interface PrHistorySyncResult {
  fetched: number;
  persisted: number;
  warning: string | null;
}

export function formatDurationHours(hours: number | null | undefined): string {
  if (hours == null || !Number.isFinite(hours)) return "—";
  if (hours < 1) {
    const mins = Math.max(1, Math.round(hours * 60));
    return `${mins}m`;
  }
  if (hours < 24) {
    return `${hours.toFixed(1)}h`;
  }
  return `${(hours / 24).toFixed(1)}d`;
}

export function formatPct(pct: number | null | undefined): string {
  if (pct == null || !Number.isFinite(pct)) return "—";
  return `${pct.toFixed(1)}%`;
}

export function formatUsd(amount: number | null | undefined): string {
  if (amount == null || !Number.isFinite(amount)) return "—";
  if (amount <= 0) return "$0.00";
  if (amount < 0.01) return `$${amount.toFixed(4)}`;
  return `$${amount.toFixed(2)}`;
}

export function formatCompactTokens(tokens: number | null | undefined): string {
  if (tokens == null || !Number.isFinite(tokens)) return "—";
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return `${Math.round(tokens)}`;
}

export function formatShortWeek(weekStart: string): string {
  if (!weekStart || weekStart.length < 10) return weekStart;
  return weekStart.slice(5, 10);
}

export function bucketTotal(b: DurationBuckets): number {
  return b.lt_1h + b.h1_to_4h + b.h4_to_24h + b.d1_to_3d + b.d3_to_7d + b.gt_7d;
}

export function durationBucketEntries(b: DurationBuckets): Array<{ label: string; count: number }> {
  return [
    { label: "<1h", count: b.lt_1h },
    { label: "1-4h", count: b.h1_to_4h },
    { label: "4-24h", count: b.h4_to_24h },
    { label: "1-3d", count: b.d1_to_3d },
    { label: "3-7d", count: b.d3_to_7d },
    { label: ">7d", count: b.gt_7d },
  ];
}
