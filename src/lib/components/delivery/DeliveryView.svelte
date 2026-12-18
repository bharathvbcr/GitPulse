<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    Clock,
    DollarSign,
    GitPullRequest,
    HardDrive,
    RefreshCw,
    RotateCcw,
    TrendingUp,
  } from "@lucide/svelte";
  import { currentRepoPath } from "../../stores/repoStore";
  import {
    fetchLocalDeliveryReport,
    formatHours,
    formatPercent,
    formatUsd,
  } from "../../delivery/client";
  import type { LocalDeliveryReport } from "../../delivery/types";

  let windowDays = $state<number>(30);
  let loading = $state(false);
  let errorMsg = $state<string | null>(null);
  let report = $state<LocalDeliveryReport | null>(null);
  let loadedKey = "";

  async function refresh() {
    const repoPath = $currentRepoPath;
    if (!repoPath) {
      report = null;
      return;
    }
    loading = true;
    errorMsg = null;
    try {
      report = await fetchLocalDeliveryReport(repoPath, windowDays);
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const repoPath = $currentRepoPath;
    const days = windowDays;
    const key = `${repoPath ?? ""}::${days}`;
    if (key === loadedKey) return;
    loadedKey = key;
    untrack(() => {
      void refresh();
    });
  });

  const metrics = $derived(report?.metrics ?? null);
</script>

<div
  class="flex-1 flex flex-col min-h-0 overflow-y-auto px-5 py-4 gap-4"
  data-testid="delivery-view"
>
  <header class="flex flex-wrap items-center justify-between gap-3">
    <div class="flex items-center gap-2.5 min-w-0">
      <TrendingUp class="w-4 h-4 text-accent shrink-0" />
      <div class="min-w-0">
        <h2 class="text-sm font-semibold text-textMain truncate">
          Delivery &amp; Agent Outcomes
        </h2>
        <p class="text-micro text-textMuted">
          Computed 100% offline from local workbench, ledger, and spend records.
        </p>
      </div>
    </div>

    <div class="flex items-center gap-2">
      <span
        class="px-2 py-0.5 rounded-[var(--gp-r-sm)] bg-surfaceRaised text-micro text-textMuted inline-flex items-center gap-1"
        data-testid="delivery-offline-badge"
      >
        <HardDrive class="w-3 h-3" />
        Offline local
      </span>

      <select
        class="gp-select text-xs"
        aria-label="Time window"
        data-testid="delivery-window-select"
        bind:value={windowDays}
      >
        <option value={7}>Last 7 days</option>
        <option value={30}>Last 30 days</option>
        <option value={90}>Last 90 days</option>
        <option value={0}>All history</option>
      </select>

      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading}
        data-testid="delivery-refresh-btn"
        onclick={() => void refresh()}
      >
        <RefreshCw class="w-3.5 h-3.5 {loading ? 'animate-spin' : ''}" />
        {loading ? "Refreshing…" : "Refresh"}
      </button>
    </div>
  </header>

  {#if !$currentRepoPath}
    <div class="rounded-[var(--gp-r-md)] bg-surface p-6 text-center text-xs text-textMuted">
      Open a repository to view local delivery and agent outcome metrics.
    </div>
  {:else if errorMsg}
    <div
      class="rounded-[var(--gp-r-md)] bg-danger/10 p-3 text-xs text-danger flex items-center gap-2"
      role="alert"
    >
      <AlertTriangle class="w-4 h-4 shrink-0" />
      <span>{errorMsg}</span>
    </div>
  {:else if metrics}
    {#if report && report.warnings.length > 0}
      <div class="rounded-[var(--gp-r-md)] bg-warning/10 p-3 flex flex-col gap-1">
        {#each report.warnings as warning}
          <div class="text-xs text-warning flex items-center gap-2">
            <AlertTriangle class="w-3.5 h-3.5 shrink-0" />
            <span>{warning}</span>
          </div>
        {/each}
      </div>
    {/if}

    <section class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-3" aria-label="Delivery summary metrics">
      <div class="rounded-[var(--gp-r-md)] bg-surface p-3.5 flex flex-col gap-1" data-testid="metric-cycle-time">
        <div class="flex items-center gap-1.5 text-micro text-textMuted">
          <Clock class="w-3.5 h-3.5" />
          <span>Task cycle time</span>
        </div>
        <div class="text-lg font-semibold text-textMain">
          {formatHours(metrics.cycle_time_median_hours)}
        </div>
        <div class="text-micro text-textMuted">
          p90 {formatHours(metrics.cycle_time_p90_hours)} · {metrics.cycle_time_sample_count} completed
        </div>
      </div>

      <div class="rounded-[var(--gp-r-md)] bg-surface p-3.5 flex flex-col gap-1" data-testid="metric-pr-latency">
        <div class="flex items-center gap-1.5 text-micro text-textMuted">
          <GitPullRequest class="w-3.5 h-3.5" />
          <span>Pull request latency</span>
        </div>
        <div class="text-lg font-semibold text-textMain">
          {formatHours(metrics.pr_merge_latency_median_hours)}
        </div>
        <div class="text-micro text-textMuted">
          Review {formatHours(metrics.pr_review_latency_median_hours)} · {metrics.pr_merged_count} merged
        </div>
      </div>

      <div class="rounded-[var(--gp-r-md)] bg-surface p-3.5 flex flex-col gap-1" data-testid="metric-verification">
        <div class="flex items-center gap-1.5 text-micro text-textMuted">
          <CheckCircle2 class="w-3.5 h-3.5" />
          <span>Verification pass rate</span>
        </div>
        <div class="text-lg font-semibold text-textMain">
          {formatPercent(metrics.verification_pass_rate)}
        </div>
        <div class="text-micro text-textMuted">
          {metrics.verification_passed} of {metrics.verification_total} checks passed
        </div>
      </div>

      <div class="rounded-[var(--gp-r-md)] bg-surface p-3.5 flex flex-col gap-1" data-testid="metric-rework">
        <div class="flex items-center gap-1.5 text-micro text-textMuted">
          <RotateCcw class="w-3.5 h-3.5" />
          <span>Rework rate</span>
        </div>
        <div class="text-lg font-semibold text-textMain">
          {formatPercent(metrics.rework_rate)}
        </div>
        <div class="text-micro text-textMuted">
          {metrics.rework_task_count} of {metrics.tasks_total} tasks reworked
        </div>
      </div>

      <div class="rounded-[var(--gp-r-md)] bg-surface p-3.5 flex flex-col gap-1" data-testid="metric-cost">
        <div class="flex items-center gap-1.5 text-micro text-textMuted">
          <DollarSign class="w-3.5 h-3.5" />
          <span>Cost per outcome</span>
        </div>
        <div class="text-lg font-semibold text-textMain">
          {formatUsd(metrics.cost_per_completed_task_usd)}
        </div>
        <div class="text-micro text-textMuted">
          Total {formatUsd(metrics.total_spend_usd)} · per PR {formatUsd(metrics.cost_per_merged_pr_usd)}
        </div>
      </div>
    </section>

    <section class="rounded-[var(--gp-r-md)] bg-surface p-4 flex flex-col gap-3">
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-xs font-semibold text-textMain">Agent Outcomes</h3>
        <span class="text-micro text-textMuted">
          {metrics.tasks_completed} done · {metrics.tasks_in_progress} in progress · {metrics.tasks_total} total
        </span>
      </div>

      {#if metrics.agent_outcomes.length === 0}
        <p class="text-xs text-textMuted py-2">
          No agent spend or verification outcomes recorded in this window yet.
        </p>
      {:else}
        <div class="overflow-x-auto">
          <table class="w-full text-left text-xs">
            <thead>
              <tr class="text-micro text-textMuted">
                <th class="py-1.5 pr-3 font-medium">Agent</th>
                <th class="py-1.5 px-3 font-medium">Completed</th>
                <th class="py-1.5 px-3 font-medium">Verification</th>
                <th class="py-1.5 px-3 font-medium">Spend</th>
                <th class="py-1.5 pl-3 font-medium">Cost / Outcome</th>
              </tr>
            </thead>
            <tbody>
              {#each metrics.agent_outcomes as row (row.agent_kind)}
                <tr class="bg-surfaceRaised/35">
                  <td class="py-2 pr-3 font-medium text-textMain">{row.agent_kind}</td>
                  <td class="py-2 px-3 text-textMuted">{row.completed_tasks}</td>
                  <td class="py-2 px-3 text-textMuted">
                    {row.verification_total > 0
                      ? `${row.verification_passed}/${row.verification_total}`
                      : "—"}
                  </td>
                  <td class="py-2 px-3 text-textMuted">{formatUsd(row.spend_usd)}</td>
                  <td class="py-2 pl-3 text-textMain">{formatUsd(row.cost_per_outcome_usd)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    {#if report}
      <footer class="flex flex-wrap items-center gap-3 text-micro text-textMuted">
        <span>Local sources:</span>
        <span>Workbench: {report.sources_available.workbench ? "ready" : "empty"}</span>
        <span>Ledger: {report.sources_available.ledger ? "ready" : "empty"}</span>
        <span>Pull request history: {report.sources_available.pr_history ? "ready" : "empty"}</span>
        <span>Spend: {report.sources_available.spend ? "ready" : "empty"}</span>
      </footer>
    {/if}
  {:else if loading}
    <div class="rounded-[var(--gp-r-md)] bg-surface p-6 text-center text-xs text-textMuted">
      Loading local delivery analytics…
    </div>
  {/if}
</div>
