<script lang="ts">
  import { onMount } from "svelte";
  import { repoStore } from "../../stores/repoStore";
  import { deliveryApi } from "../../delivery/deliveryClient";
  import {
    DELIVERY_WINDOWS,
    bucketTotal,
    durationBucketEntries,
    formatCompactTokens,
    formatDurationHours,
    formatPct,
    formatShortWeek,
    formatUsd,
    type DeliveryActorFilter,
    type DeliveryWindowDays,
    type LocalDeliveryReport,
  } from "../../delivery/types";
  import {
    CheckCircle2,
    Clock,
    DollarSign,
    Gauge,
    GitPullRequest,
    Info,
    RefreshCw,
    RotateCcw,
    TriangleAlert,
    Download,
  } from "@lucide/svelte";

  let {
    initialReport = null,
    initialError = null,
    autoLoad = true,
  }: {
    initialReport?: LocalDeliveryReport | null;
    initialError?: string | null;
    autoLoad?: boolean;
  } = $props();

  let windowDays = $state<DeliveryWindowDays>(30);
  let actorFilter = $state<DeliveryActorFilter>("all");
  let repoScope = $state<string>("current");
  let loadedReport = $state<LocalDeliveryReport | null>(null);
  let loadedError = $state<string | null>(null);
  let loading = $state(false);
  let syncingPrs = $state(false);
  let syncNotice = $state<string | null>(null);

  const report = $derived(loadedReport ?? initialReport);
  const error = $derived(loadedError ?? initialError);

  const openRepos = $derived(
    ($repoStore.tabs ?? []).map((t) => ({
      path: t.repoPath,
      name: t.repoName || t.repoPath.split(/[\\/]/).pop() || t.repoPath,
    })),
  );

  const activeRepoPath = $derived($repoStore.repoPath ?? openRepos[0]?.path ?? "");

  const selectedRepoPaths = $derived.by(() => {
    if (repoScope === "all" && openRepos.length > 0) {
      return openRepos.map((r) => r.path);
    }
    if (repoScope !== "current" && repoScope !== "all") {
      return [repoScope];
    }
    return activeRepoPath ? [activeRepoPath] : [];
  });

  async function loadReport() {
    const paths = selectedRepoPaths;
    if (paths.length === 0) {
      return;
    }
    loading = true;
    loadedError = null;
    try {
      loadedReport = await deliveryApi.report(paths, windowDays, actorFilter);
    } catch (e) {
      loadedError = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  async function handleSyncPrHistory() {
    const target = selectedRepoPaths[0] ?? activeRepoPath;
    if (!target) return;
    syncingPrs = true;
    syncNotice = null;
    try {
      const res = await deliveryApi.syncPrHistory(target, 100);
      syncNotice = res.warning
        ? `Synced ${res.persisted} PRs (${res.warning})`
        : `Persisted ${res.persisted} PR records locally for offline analytics.`;
      await loadReport();
    } catch (e) {
      syncNotice = e instanceof Error ? e.message : String(e);
    } finally {
      syncingPrs = false;
    }
  }

  onMount(() => {
    if (autoLoad && !initialReport && selectedRepoPaths.length > 0) {
      void loadReport();
    }
  });

  const maxWeeklyTasks = $derived.by(() => {
    if (!report) return 1;
    let m = 1;
    for (const w of report.tasks.weekly_throughput) {
      m = Math.max(m, w.created, w.completed, w.open_backlog);
    }
    return m;
  });

  const maxWeeklyPrs = $derived.by(() => {
    if (!report) return 1;
    let m = 1;
    for (const w of report.pull_requests.weekly_merged) {
      m = Math.max(m, w.merged + w.closed_unmerged);
    }
    return m;
  });

  function setWindow(days: DeliveryWindowDays) {
    windowDays = days;
    if (autoLoad) void loadReport();
  }

  function setActor(next: DeliveryActorFilter) {
    actorFilter = next;
    if (autoLoad) void loadReport();
  }

  function setRepoScope(next: string) {
    repoScope = next;
    if (autoLoad) void loadReport();
  }
</script>

<div class="flex-1 min-h-0 overflow-y-auto p-4 md:p-5 flex flex-col gap-4" data-testid="delivery-view">
  <!-- Header + Filters -->
  <div class="gp-card p-4 flex flex-col gap-3">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <div class="flex flex-wrap items-center gap-2">
          <Gauge size={18} class="text-accent" />
          <h2 class="text-sm font-semibold text-textPrimary m-0">Delivery &amp; coding-agent outcomes</h2>
          <span class="gp-chip" data-tone="ok">Local-first · Offline</span>
          {#if report}
            <span class="gp-chip" data-tone="neutral">Last {report.window_days}d</span>
          {/if}
        </div>
        <p class="text-xs text-textMuted mt-1 mb-0">
          Measured directly from persisted local task transitions, PR timestamps, verification verdicts, and local token spend.
        </p>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={syncingPrs || selectedRepoPaths.length === 0}
          onclick={handleSyncPrHistory}
          data-testid="delivery-sync-prs"
        >
          <Download size={12} class={syncingPrs ? "animate-pulse text-accent" : ""} />
          <span>{syncingPrs ? "Syncing PRs…" : "Sync PR history"}</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={loading || selectedRepoPaths.length === 0}
          onclick={loadReport}
          data-testid="delivery-refresh"
        >
          <RefreshCw size={12} class={loading ? "animate-spin text-accent" : ""} />
          <span>{loading ? "Refreshing…" : "Refresh"}</span>
        </button>
      </div>
    </div>

    <!-- Filter Controls -->
    <div class="flex flex-wrap items-center gap-3 pt-2 border-t border-border/60">
      <!-- Window -->
      <div class="flex items-center gap-1.5" role="group" aria-label="Time window">
        <span class="text-micro text-textMuted">Window:</span>
        {#each DELIVERY_WINDOWS as d (d)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-pressed={windowDays === d}
            onclick={() => setWindow(d)}
          >
            {d}d
          </button>
        {/each}
      </div>

      <!-- Actor -->
      <div class="flex items-center gap-1.5" role="group" aria-label="Actor filter">
        <span class="text-micro text-textMuted">Actor:</span>
        {#each (["all", "agent", "human"] as const) as a (a)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-pressed={actorFilter === a}
            onclick={() => setActor(a)}
          >
            {a === "all" ? "All" : a === "agent" ? "Agents" : "Human"}
          </button>
        {/each}
      </div>

      <!-- Repository scope -->
      {#if openRepos.length > 0}
        <label class="flex items-center gap-1.5 text-micro text-textMuted">
          <span>Repo:</span>
          <select
            class="gp-input text-xs py-1 px-2"
            value={repoScope}
            onchange={(e) => setRepoScope((e.currentTarget as HTMLSelectElement).value)}
            aria-label="Repository filter"
          >
            <option value="current">Current repository</option>
            {#if openRepos.length > 1}
              <option value="all">All open repositories ({openRepos.length})</option>
            {/if}
            {#each openRepos as r (r.path)}
              <option value={r.path}>{r.name}</option>
            {/each}
          </select>
        </label>
      {/if}
    </div>

    {#if syncNotice}
      <div class="gp-notice" data-tone="info" role="status">
        <Info size={14} class="shrink-0 mt-px" />
        <p class="m-0 text-xs">{syncNotice}</p>
      </div>
    {/if}
  </div>

  {#if error && !report}
    <div class="gp-notice" data-tone="danger" role="alert">
      <TriangleAlert size={14} class="shrink-0 mt-px" />
      <div class="min-w-0 flex-1">
        <p class="m-0 text-xs font-medium">Could not compute local delivery analytics.</p>
        <p class="m-0 mt-0.5 text-meta font-mono text-textMuted">{error}</p>
      </div>
    </div>
  {:else if !report}
    <div class="gp-card p-6 text-center text-xs text-textMuted">
      {#if loading}
        Computing local delivery metrics from workbench, ledger, and spend stores…
      {:else}
        Open a repository and click Refresh to inspect local delivery metrics.
      {/if}
    </div>
  {:else}
    <!-- Honesty & Completeness Strip -->
    <div class="gp-card p-3 flex flex-col gap-2" data-testid="delivery-completeness">
      <div class="flex flex-wrap items-center justify-between gap-2 text-meta">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-textMuted">Data sources:</span>
          <span class="gp-chip" data-tone={report.completeness.workbench_available ? "ok" : "warn"}>
            Workbench {report.completeness.workbench_available ? "OK" : "Missing"}
          </span>
          <span class="gp-chip" data-tone={report.completeness.ledger_available ? "ok" : "warn"}>
            Ledger {report.completeness.ledger_available ? "OK" : "Missing"}
          </span>
          <span class="gp-chip" data-tone={report.completeness.pr_history_available ? "ok" : "neutral"}>
            PR History {report.completeness.pr_history_available ? "OK" : "Empty"}
          </span>
          <span class="gp-chip" data-tone={report.completeness.spend_available ? "ok" : "neutral"}>
            Local Spend {report.completeness.spend_available ? "OK" : "None"}
          </span>
          {#if report.completeness.truncated}
            <span class="gp-chip" data-tone="warn">Truncated scan</span>
          {/if}
        </div>
        <span class="text-textMuted font-mono">
          {report.window_start_utc.slice(0, 10)} → {report.window_end_utc.slice(0, 10)} · {report.repo_paths.length} repo{report.repo_paths.length === 1 ? "" : "s"}
        </span>
      </div>

      {#if report.completeness.caveats.length > 0}
        <div class="flex flex-col gap-1 pt-1">
          {#each report.completeness.caveats as caveat (caveat)}
            <div class="flex items-start gap-1.5 text-meta text-textMuted">
              <Info size={12} class="shrink-0 mt-0.5 text-info" />
              <span>{caveat}</span>
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <!-- Primary KPI Grid -->
    <div class="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-4 gap-3">
      <!-- 1. Task Cycle Time -->
      <div class="gp-card p-3.5 flex flex-col justify-between gap-2" data-testid="kpi-cycle-time">
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label flex items-center gap-1.5">
            <Clock size={13} class="text-accent" />
            Task cycle time
          </span>
          <span class="gp-chip" data-tone="neutral">n={report.tasks.cycle_time_sample_count}</span>
        </div>
        <div class="flex items-baseline gap-2">
          <span class="text-display font-semibold text-textPrimary">
            {formatDurationHours(report.tasks.median_cycle_time_hours)}
          </span>
          <span class="text-xs text-textMuted">
            median · p90 {formatDurationHours(report.tasks.p90_cycle_time_hours)}
          </span>
        </div>
        <p class="text-meta text-textMuted m-0">
          {report.tasks.completed_count} completed · {report.tasks.open_count} open in last {report.window_days}d
        </p>
        {#if bucketTotal(report.tasks.cycle_time_buckets) > 0}
          {@const total = bucketTotal(report.tasks.cycle_time_buckets)}
          <div class="flex flex-col gap-1 pt-1">
            <div class="flex h-1.5 w-full rounded overflow-hidden bg-surfaceHover/60">
              {#each durationBucketEntries(report.tasks.cycle_time_buckets) as b, idx (b.label)}
                {#if b.count > 0}
                  <div
                    class={idx < 2 ? "bg-ok/80" : idx < 4 ? "bg-info/80" : "bg-warn/80"}
                    style="width: {(b.count / total) * 100}%"
                    title="{b.label}: {b.count}"
                  ></div>
                {/if}
              {/each}
            </div>
            <div class="flex justify-between text-[10px] text-textMuted font-mono">
              <span>&lt;1h: {report.tasks.cycle_time_buckets.lt_1h}</span>
              <span>1-24h: {report.tasks.cycle_time_buckets.h1_to_4h + report.tasks.cycle_time_buckets.h4_to_24h}</span>
              <span>&gt;1d: {report.tasks.cycle_time_buckets.d1_to_3d + report.tasks.cycle_time_buckets.d3_to_7d + report.tasks.cycle_time_buckets.gt_7d}</span>
            </div>
          </div>
        {/if}
      </div>

      <!-- 2. PR Review & Merge Latency -->
      <div class="gp-card p-3.5 flex flex-col justify-between gap-2" data-testid="kpi-pr-latency">
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label flex items-center gap-1.5">
            <GitPullRequest size={13} class="text-info" />
            PR turnaround
          </span>
          <span class="gp-chip" data-tone="neutral">
            {report.pull_requests.merged_count} merged
          </span>
        </div>
        <div class="grid grid-cols-2 gap-2">
          <div>
            <div class="text-lg font-semibold text-textPrimary">
              {formatDurationHours(report.pull_requests.median_time_to_first_review_hours)}
            </div>
            <div class="text-meta text-textMuted">
              1st review (n={report.pull_requests.review_sample_count})
            </div>
          </div>
          <div>
            <div class="text-lg font-semibold text-textPrimary">
              {formatDurationHours(report.pull_requests.median_time_to_merge_hours)}
            </div>
            <div class="text-meta text-textMuted">
              to merge (n={report.pull_requests.merge_sample_count})
            </div>
          </div>
        </div>
        <p class="text-meta text-textMuted m-0">
          p90 review {formatDurationHours(report.pull_requests.p90_time_to_first_review_hours)} · p90 merge {formatDurationHours(report.pull_requests.p90_time_to_merge_hours)}
        </p>
      </div>

      <!-- 3. First-Pass Verification Rate -->
      <div class="gp-card p-3.5 flex flex-col justify-between gap-2" data-testid="kpi-verification">
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label flex items-center gap-1.5">
            <CheckCircle2 size={13} class="text-ok" />
            First-pass verification
          </span>
          <span class="gp-chip" data-tone="neutral">n={report.outcomes.verified_tasks}</span>
        </div>
        <div class="flex items-baseline gap-2">
          <span class="text-display font-semibold text-textPrimary">
            {formatPct(report.outcomes.first_pass_verification_rate_pct)}
          </span>
        </div>
        <p class="text-meta text-textMuted m-0">
          {report.outcomes.verified_tasks > 0
            ? `${report.outcomes.first_pass_verified_tasks} of ${report.outcomes.verified_tasks} verified tasks passed first run`
            : `No verification verdicts recorded in last ${report.window_days}d`}
        </p>
      </div>

      <!-- 4. Rework & Cost Efficiency -->
      <div class="gp-card p-3.5 flex flex-col justify-between gap-2" data-testid="kpi-rework-cost">
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label flex items-center gap-1.5">
            <RotateCcw size={13} class="text-warn" />
            Rework &amp; cost
          </span>
          <span class="gp-chip" data-tone="neutral">n={report.outcomes.rework_evaluated_tasks}</span>
        </div>
        <div class="grid grid-cols-2 gap-2">
          <div>
            <div class="text-lg font-semibold text-textPrimary">
              {formatPct(report.outcomes.rework_rate_pct)}
            </div>
            <div class="text-meta text-textMuted">
              rework ({report.outcomes.reopened_tasks} reopened, {report.outcomes.repeated_run_tasks} multi-run)
            </div>
          </div>
          <div>
            <div class="text-lg font-semibold text-textPrimary flex items-center gap-0.5">
              <DollarSign size={14} class="text-textMuted" />
              <span>{formatUsd(report.efficiency.cost_per_completed_task_usd).replace(/^\$/, "")}</span>
            </div>
            <div class="text-meta text-textMuted">
              / task · {formatUsd(report.efficiency.cost_per_merged_pr_usd)} / PR
            </div>
          </div>
        </div>
        <p class="text-meta text-textMuted m-0">
          Total spend {formatUsd(report.efficiency.total_cost_usd)} ({formatCompactTokens(report.efficiency.total_tokens)} tokens)
        </p>
      </div>
    </div>

    <!-- Charts Row: Weekly Task Burnup + Weekly PR Throughput -->
    <div class="grid grid-cols-1 lg:grid-cols-2 gap-3">
      <!-- Weekly Task Throughput & Backlog Burnup -->
      <div class="gp-card p-4 flex flex-col gap-3">
        <div class="flex items-center justify-between gap-2">
          <div>
            <h3 class="text-xs font-semibold text-textPrimary m-0">Weekly task throughput &amp; backlog burnup</h3>
            <p class="text-meta text-textMuted m-0">Created vs completed tasks per week and open backlog trajectory</p>
          </div>
          <div class="flex items-center gap-2 text-[11px] text-textMuted">
            <span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-sm bg-ok/80"></span>Completed</span>
            <span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-sm bg-info/70"></span>Created</span>
            <span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-sm bg-warn/70"></span>Backlog</span>
          </div>
        </div>

        <div class="flex items-end gap-1.5 h-32 pt-2 overflow-x-auto">
          {#each report.tasks.weekly_throughput as wk (wk.week_start)}
            <div class="flex-1 min-w-8 flex flex-col items-center gap-1 h-full justify-end">
              <div class="w-full flex items-end justify-center gap-0.5 flex-1">
                <div
                  class="w-2 rounded-t bg-info/70"
                  style="height: {Math.max(2, Math.round((wk.created / maxWeeklyTasks) * 100))}%"
                  title="Week {wk.week_start}: {wk.created} created"
                ></div>
                <div
                  class="w-2 rounded-t bg-ok/80"
                  style="height: {Math.max(2, Math.round((wk.completed / maxWeeklyTasks) * 100))}%"
                  title="Week {wk.week_start}: {wk.completed} completed"
                ></div>
                <div
                  class="w-1.5 rounded-t bg-warn/65"
                  style="height: {Math.max(2, Math.round((wk.open_backlog / maxWeeklyTasks) * 100))}%"
                  title="Week {wk.week_start}: {wk.open_backlog} open backlog"
                ></div>
              </div>
              <span class="text-[10px] font-mono text-textMuted">{formatShortWeek(wk.week_start)}</span>
            </div>
          {/each}
        </div>
      </div>

      <!-- Weekly Merged PRs -->
      <div class="gp-card p-4 flex flex-col gap-3">
        <div class="flex items-center justify-between gap-2">
          <div>
            <h3 class="text-xs font-semibold text-textPrimary m-0">Weekly merged pull requests</h3>
            <p class="text-meta text-textMuted m-0">
              {report.pull_requests.merged_count} merged · {report.pull_requests.closed_unmerged_count} closed unmerged · {report.pull_requests.open_count} open
            </p>
          </div>
          <div class="flex items-center gap-2 text-[11px] text-textMuted">
            <span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-sm bg-accent/80"></span>Merged</span>
            <span class="inline-flex items-center gap-1"><span class="w-2 h-2 rounded-sm bg-textMuted/40"></span>Closed</span>
          </div>
        </div>

        <div class="flex items-end gap-1.5 h-32 pt-2 overflow-x-auto">
          {#each report.pull_requests.weekly_merged as wk (wk.week_start)}
            <div class="flex-1 min-w-8 flex flex-col items-center gap-1 h-full justify-end">
              <div class="w-full flex flex-col items-center justify-end flex-1">
                {#if wk.closed_unmerged > 0}
                  <div
                    class="w-3.5 rounded-t bg-textMuted/40"
                    style="height: {Math.max(3, Math.round((wk.closed_unmerged / maxWeeklyPrs) * 100))}%"
                    title="Week {wk.week_start}: {wk.closed_unmerged} closed unmerged"
                  ></div>
                {/if}
                <div
                  class="w-3.5 rounded-t bg-accent/80"
                  style="height: {wk.merged > 0 ? Math.max(4, Math.round((wk.merged / maxWeeklyPrs) * 100)) : 2}%"
                  title="Week {wk.week_start}: {wk.merged} merged"
                ></div>
              </div>
              <span class="text-[10px] font-mono text-textMuted">{formatShortWeek(wk.week_start)}</span>
            </div>
          {/each}
        </div>
      </div>
    </div>

    <!-- Agent vs Human + Per-Agent Efficiency Tables -->
    <div class="grid grid-cols-1 lg:grid-cols-2 gap-3">
      <!-- Agent vs Human Outcomes -->
      <div class="gp-card p-4 flex flex-col gap-2.5">
        <h3 class="text-xs font-semibold text-textPrimary m-0">Agent vs human outcomes</h3>
        <div class="overflow-x-auto">
          <table class="w-full text-xs border-collapse">
            <thead>
              <tr class="text-left text-meta text-textMuted border-b border-border/60">
                <th class="py-1.5 pr-2 font-medium">Actor</th>
                <th class="py-1.5 px-2 font-medium text-right">Completed</th>
                <th class="py-1.5 px-2 font-medium text-right">Median cycle</th>
                <th class="py-1.5 px-2 font-medium text-right">1st-pass verify</th>
                <th class="py-1.5 pl-2 font-medium text-right">Rework</th>
              </tr>
            </thead>
            <tbody>
              {#each report.outcomes.by_actor as row (row.actor_kind)}
                <tr class="border-b border-border/30 last:border-0">
                  <td class="py-2 pr-2 font-medium capitalize text-textPrimary">{row.actor_kind}</td>
                  <td class="py-2 px-2 text-right font-mono">{row.completed_tasks}</td>
                  <td class="py-2 px-2 text-right font-mono">{formatDurationHours(row.median_cycle_time_hours)}</td>
                  <td class="py-2 px-2 text-right font-mono">
                    {formatPct(row.first_pass_verification_rate_pct)}
                    <span class="text-textMuted text-[10px]">({row.verified_tasks})</span>
                  </td>
                  <td class="py-2 pl-2 text-right font-mono">
                    {formatPct(row.rework_rate_pct)}
                    <span class="text-textMuted text-[10px]">({row.rework_evaluated_tasks})</span>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </div>

      <!-- Per-Agent Cost & Outcome Efficiency -->
      <div class="gp-card p-4 flex flex-col gap-2.5">
        <h3 class="text-xs font-semibold text-textPrimary m-0">Cost &amp; outcomes by coding agent</h3>
        {#if report.efficiency.by_agent.length === 0}
          <p class="text-xs text-textMuted m-0">
            No agent-attributed tasks or token spend recorded in this window.
          </p>
        {:else}
          <div class="overflow-x-auto">
            <table class="w-full text-xs border-collapse">
              <thead>
                <tr class="text-left text-meta text-textMuted border-b border-border/60">
                  <th class="py-1.5 pr-2 font-medium">Agent</th>
                  <th class="py-1.5 px-2 font-medium text-right">Tasks</th>
                  <th class="py-1.5 px-2 font-medium text-right">1st-pass</th>
                  <th class="py-1.5 px-2 font-medium text-right">Tokens</th>
                  <th class="py-1.5 px-2 font-medium text-right">Spend</th>
                  <th class="py-1.5 pl-2 font-medium text-right">$/Task</th>
                </tr>
              </thead>
              <tbody>
                {#each report.efficiency.by_agent as row (row.agent_kind)}
                  <tr class="border-b border-border/30 last:border-0">
                    <td class="py-2 pr-2 font-medium text-textPrimary">{row.agent_kind}</td>
                    <td class="py-2 px-2 text-right font-mono">{row.completed_tasks}</td>
                    <td class="py-2 px-2 text-right font-mono">{formatPct(row.first_pass_rate_pct)}</td>
                    <td class="py-2 px-2 text-right font-mono">{formatCompactTokens(row.total_tokens)}</td>
                    <td class="py-2 px-2 text-right font-mono">{formatUsd(row.total_cost_usd)}</td>
                    <td class="py-2 pl-2 text-right font-mono">{formatUsd(row.cost_per_completed_task_usd)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
      </div>
    </div>
  {/if}
</div>
