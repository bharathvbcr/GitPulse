/**
 * Offline local delivery & agent-outcome analytics types (solo repository).
 * Mirrors `src-tauri/src/insights/delivery.rs`.
 */

export interface AgentOutcomeRow {
  agent_kind: string;
  completed_tasks: number;
  verification_passed: number;
  verification_total: number;
  spend_usd: number;
  spend_nano_usd: number;
  cost_per_outcome_usd?: number | null;
}

export interface DeliveryMetrics {
  window_days: number;
  tasks_total: number;
  tasks_completed: number;
  tasks_in_progress: number;
  cycle_time_median_hours?: number | null;
  cycle_time_p90_hours?: number | null;
  cycle_time_sample_count: number;
  pr_merged_count: number;
  pr_review_latency_median_hours?: number | null;
  pr_merge_latency_median_hours?: number | null;
  pr_sample_count: number;
  verification_total: number;
  verification_passed: number;
  verification_pass_rate?: number | null;
  rework_task_count: number;
  rework_rate?: number | null;
  total_spend_usd: number;
  total_spend_nano_usd: number;
  cost_per_completed_task_usd?: number | null;
  cost_per_merged_pr_usd?: number | null;
  agent_outcomes: AgentOutcomeRow[];
}

export interface DeliverySourcesStatus {
  workbench: boolean;
  ledger: boolean;
  spend: boolean;
  pr_history: boolean;
}

export interface LocalDeliveryReport {
  repo_path: string;
  generated_at: string;
  offline: boolean;
  metrics: DeliveryMetrics;
  sources_available: DeliverySourcesStatus;
  warnings: string[];
}
