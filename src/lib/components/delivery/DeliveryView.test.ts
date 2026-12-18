import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import DeliveryView from "./DeliveryView.svelte";
import type { LocalDeliveryReport } from "../../delivery/types";

function sampleReport(overrides: Partial<LocalDeliveryReport> = {}): LocalDeliveryReport {
  return {
    window_days: 30,
    window_start_utc: "2026-11-17T00:00:00Z",
    window_end_utc: "2026-12-17T00:00:00Z",
    actor_filter: "all",
    repo_paths: ["/tmp/demo-repo"],
    measured_at_utc: "2026-12-17T00:00:00Z",
    tasks: {
      completed_count: 14,
      open_count: 5,
      cycle_time_sample_count: 14,
      median_cycle_time_hours: 6.5,
      p90_cycle_time_hours: 28.0,
      cycle_time_buckets: {
        lt_1h: 2,
        h1_to_4h: 4,
        h4_to_24h: 6,
        d1_to_3d: 2,
        d3_to_7d: 0,
        gt_7d: 0,
      },
      weekly_throughput: [
        {
          week_start: "2026-11-30",
          created: 6,
          completed: 5,
          cumulative_created: 10,
          cumulative_completed: 7,
          open_backlog: 3,
        },
        {
          week_start: "2026-12-07",
          created: 7,
          completed: 9,
          cumulative_created: 17,
          cumulative_completed: 16,
          open_backlog: 1,
        },
      ],
    },
    pull_requests: {
      merged_count: 9,
      closed_unmerged_count: 1,
      open_count: 2,
      review_sample_count: 8,
      merge_sample_count: 9,
      median_time_to_first_review_hours: 1.5,
      p90_time_to_first_review_hours: 5.2,
      median_time_to_merge_hours: 8.0,
      p90_time_to_merge_hours: 36.0,
      review_buckets: { lt_1h: 3, h1_to_4h: 4, h4_to_24h: 1, d1_to_3d: 0, d3_to_7d: 0, gt_7d: 0 },
      merge_buckets: { lt_1h: 1, h1_to_4h: 2, h4_to_24h: 4, d1_to_3d: 2, d3_to_7d: 0, gt_7d: 0 },
      weekly_merged: [
        { week_start: "2026-11-30", merged: 4, closed_unmerged: 1 },
        { week_start: "2026-12-07", merged: 5, closed_unmerged: 0 },
      ],
    },
    outcomes: {
      verified_tasks: 10,
      first_pass_verified_tasks: 8,
      first_pass_verification_rate_pct: 80.0,
      rework_evaluated_tasks: 14,
      reopened_tasks: 1,
      repeated_run_tasks: 2,
      rework_tasks: 3,
      rework_rate_pct: 21.4,
      by_actor: [
        {
          actor_kind: "agent",
          completed_tasks: 10,
          median_cycle_time_hours: 5.0,
          verified_tasks: 8,
          first_pass_verified_tasks: 7,
          first_pass_verification_rate_pct: 87.5,
          rework_evaluated_tasks: 10,
          rework_tasks: 2,
          rework_rate_pct: 20.0,
        },
        {
          actor_kind: "human",
          completed_tasks: 4,
          median_cycle_time_hours: 9.0,
          verified_tasks: 2,
          first_pass_verified_tasks: 1,
          first_pass_verification_rate_pct: 50.0,
          rework_evaluated_tasks: 4,
          rework_tasks: 1,
          rework_rate_pct: 25.0,
        },
      ],
    },
    efficiency: {
      total_cost_usd: 14.0,
      total_cost_nano_usd: 14_000_000_000,
      total_input_tokens: 1_200_000,
      total_output_tokens: 300_000,
      total_tokens: 1_500_000,
      cost_per_completed_task_usd: 1.0,
      tokens_per_completed_task: 107_142,
      cost_per_merged_pr_usd: 1.56,
      tokens_per_merged_pr: 166_666,
      by_agent: [
        {
          agent_kind: "claude",
          completed_tasks: 10,
          verified_tasks: 8,
          first_pass_rate_pct: 87.5,
          rework_rate_pct: 20.0,
          total_cost_usd: 14.0,
          total_cost_nano_usd: 14_000_000_000,
          total_input_tokens: 1_200_000,
          total_output_tokens: 300_000,
          total_tokens: 1_500_000,
          cost_per_completed_task_usd: 1.0,
        },
      ],
    },
    completeness: {
      workbench_available: true,
      ledger_available: true,
      pr_history_available: true,
      spend_available: true,
      truncated: false,
      caveats: [],
    },
    ...overrides,
  };
}

describe("DeliveryView", () => {
  it("renders local delivery KPIs, sample sizes, and agent-vs-human outcomes", () => {
    const { body } = render(DeliveryView, {
      props: { initialReport: sampleReport(), autoLoad: false },
    });
    expect(body).toContain("Local-first");
    expect(body).toContain("n=14");
    expect(body).toContain("6.5h");
    expect(body).toContain("80.0%");
    expect(body).toContain("21.4%");
    expect(body).toContain("1.5h");
    expect(body).toContain("8.0h");
    expect(body).toContain("claude");
    expect(body).toContain("2026-11-17");
  });

  it("renders honesty caveats and em-dashes instead of zeros when data sources are missing", () => {
    const emptyReport = sampleReport({
      tasks: {
        completed_count: 0,
        open_count: 0,
        cycle_time_sample_count: 0,
        median_cycle_time_hours: null,
        p90_cycle_time_hours: null,
        cycle_time_buckets: { lt_1h: 0, h1_to_4h: 0, h4_to_24h: 0, d1_to_3d: 0, d3_to_7d: 0, gt_7d: 0 },
        weekly_throughput: [],
      },
      outcomes: {
        verified_tasks: 0,
        first_pass_verified_tasks: 0,
        first_pass_verification_rate_pct: null,
        rework_evaluated_tasks: 0,
        reopened_tasks: 0,
        repeated_run_tasks: 0,
        rework_tasks: 0,
        rework_rate_pct: null,
        by_actor: [],
      },
      completeness: {
        workbench_available: false,
        ledger_available: false,
        pr_history_available: false,
        spend_available: false,
        truncated: true,
        caveats: ["No historical pull request timestamps are stored locally yet."],
      },
    });
    const { body } = render(DeliveryView, {
      props: { initialReport: emptyReport, autoLoad: false },
    });
    expect(body).toContain("Truncated scan");
    expect(body).toContain("No historical pull request timestamps are stored locally yet.");
    expect(body).toContain("No verification verdicts recorded");
    expect(body).toContain("—");
  });
});
