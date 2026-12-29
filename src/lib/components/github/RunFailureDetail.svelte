<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What failed in one workflow run: its failed jobs, their failed steps and
   * the end of a job's log. Mounted only while a person has the run's row
   * open, so the run listing spends no GitHub calls on it. Logs come through
   * the same cached read a pull request's checks use.
   */
  import { untrack } from "svelte";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { failedCheckMessage, handToAgent, type AgentTarget } from "../../github/agentHandoff";
  import type { CheckRunLogsReport, FailedRunJob, FailedRunJobsReport } from "../../github/types";
  import { toastStore } from "../../stores/toastStore";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";

  let {
    repoPath,
    runId,
    workflowName,
    branch,
    headSha,
  }: {
    repoPath: string;
    runId: number;
    workflowName: string;
    branch: string;
    headSha: string;
  } = $props();

  let report = $state<FailedRunJobsReport | null>(null);
  let loadError = $state<string | null>(null);
  let openJobId = $state<number | null>(null);
  let logs = $state<Record<number, CheckRunLogsReport>>({});
  let logLoadingId = $state<number | null>(null);
  let sending = $state(false);
  let guard: AsyncGuard | null = null;

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  async function load() {
    guard?.cancel();
    const live = createAsyncGuard();
    guard = live;
    report = null;
    loadError = null;
    openJobId = null;
    logs = {};
    logLoadingId = null;
    try {
      const next = await invoke<FailedRunJobsReport>("cmd_github_run_failed_jobs", { repoPath, runId });
      if (!live.isLive()) return;
      if (!next.available) {
        loadError = failure("load", "the failed jobs", next.error ?? "");
        return;
      }
      report = next;
      if (next.jobs.length > 0) await openLog(next.jobs[0]);
    } catch (error) {
      if (live.isLive()) loadError = failure("load", "the failed jobs", error);
    }
  }

  async function openLog(job: FailedRunJob) {
    const live = guard;
    if (!live) return;
    openJobId = job.id;
    if (logs[job.id]?.available || logLoadingId === job.id) return;
    logLoadingId = job.id;
    let next: CheckRunLogsReport;
    try {
      next = await invoke<CheckRunLogsReport>("cmd_github_pr_check_logs", { repoPath, checkRunId: job.id, headOid: headSha });
    } catch (error) {
      next = {
        available: false, check_run_id: job.id, head_oid: headSha, cached: false, failed_steps: [],
        log_tail: "", truncated: false, total_bytes: 0, error: failure("load", "the job log", error),
      };
    }
    if (!live.isLive()) return;
    logs = { ...logs, [job.id]: next };
    if (logLoadingId === job.id) logLoadingId = null;
  }

  const key = $derived(`${repoPath}:${runId}:${headSha}`);
  $effect(() => {
    void key;
    untrack(() => void load());
    return () => guard?.cancel();
  });

  async function send(text: string, target: AgentTarget) {
    if (sending) return;
    sending = true;
    try {
      if ((await handToAgent(text, target, repoPath)) && target === "terminal") {
        toastStore.success("The failure is in the agent's input line. Read it, then send it.");
      }
    } finally {
      sending = false;
    }
  }
</script>

<div class="space-y-2 pt-2 text-micro" data-testid="run-failure-detail">
  {#if loadError}
    <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
      <span class="min-w-0 wrap-break-word">{loadError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void load()}>Try again</button>
    </div>
  {:else if !report}
    <Skeleton variant="text" count={2} />
  {:else if report.jobs.length === 0}
    <div class="text-textMuted">GitHub reports no failed job in this run. Open it there for the rest.</div>
  {:else}
    {#each report.jobs as job (job.id)}
      {@const log = logs[job.id]}
      {@const isOpen = openJobId === job.id}
      <div class="space-y-1.5" data-testid="run-failed-job">
        <div class="flex items-center justify-between gap-2">
          <span class="min-w-0 truncate font-mono text-textPrimary">{job.name || "Unnamed job"}</span>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            aria-expanded={isOpen}
            onclick={() => (isOpen ? (openJobId = null) : void openLog(job))}
          >{isOpen ? "Hide log" : "Show log"}</button>
        </div>
        {#each job.failed_steps as step, index (index)}
          <div class="font-mono text-danger wrap-break-word">Step failed: {step}</div>
        {/each}
        {#if isOpen}
          {#if logLoadingId === job.id}
            <Skeleton variant="text" count={2} />
          {:else if log && !log.available}
            <div class="flex items-center justify-between gap-2">
              <span class="min-w-0 text-warn wrap-break-word">{log.error || "Job logs unavailable."}</span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void openLog(job)}>Try again</button>
            </div>
          {:else if log}
            {@const text = failedCheckMessage({ check: { name: job.name, workflow_name: workflowName }, logs: log, branch, headOid: headSha })}
            {#if log.log_tail}
              <pre class="max-h-56 overflow-auto rounded bg-background/90 border border-edge p-2 font-mono text-micro whitespace-pre-wrap text-textPrimary/90 select-text">{log.log_tail}</pre>
            {:else}
              <div class="text-textMuted">Job log output was empty.</div>
            {/if}
            {#if log.truncated}
              <div class="text-warn">Showing the end of {Math.round(log.total_bytes / 1024)} KiB of log output.</div>
            {/if}
            <div class="flex flex-wrap items-center gap-2">
              <button type="button" class="gp-btn" data-size="sm" data-testid="run-send-to-agent" disabled={sending || !text} onclick={() => void send(text, "terminal")}>Send to agent</button>
              <button type="button" class="gp-btn" data-size="sm" disabled={sending || !text} onclick={() => void send(text, "mavi")}>Send to Manvi</button>
            </div>
          {/if}
        {/if}
      </div>
    {/each}
    {#if report.failed_total > report.jobs.length}
      <div class="text-warn">Showing {report.jobs.length} of {report.failed_total} failed jobs; the rest are on GitHub.</div>
    {/if}
  {/if}
</div>
