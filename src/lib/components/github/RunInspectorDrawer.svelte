<script lang="ts">
  /**
   * Shared slide-over inspector for GitHub Actions workflow runs and PR checks.
   *
   * Shows the job and step tree (`cmd_github_run_jobs`), loads bounded failure
   * logs (`cmd_github_job_log`) with client-side search, handles cancelled /
   * skipped / running jobs calmly without error states, and dispatches failing
   * excerpts to the terminal agent or Mavi in one click.
   */
  import {
    AlertCircle,
    Ban,
    Bot,
    CheckCircle2,
    CircleDashed,
    ExternalLink,
    LoaderCircle,
    RefreshCw,
    Search,
    Terminal,
    X,
    XCircle,
  } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { openExternal } from "../../desktop/openExternal";
  import {
    filterLogLines,
    formatBytes,
    formatCiFailureForAgent,
    formatDuration,
    jobLogCache,
    jobLogCacheKey,
    nonFailedJobNotice,
    outcomeStatusLabel,
    outcomeTone,
    runJobsCache,
    runJobsCacheKey,
  } from "../../github/runInspector";
  import type {
    RunOutcome,
    WorkflowJobInfo,
    WorkflowJobLog,
    WorkflowRunJobs,
  } from "../../github/types";
  import { invoke } from "../../ipc/invoke";
  import { composeMaviThread } from "../../mavi/navigate";
  import { portal } from "../../dom/portal";
  import { toastStore } from "../../stores/toastStore";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { trapFocus } from "../../ui/focusTrap";
  import { LAYERS } from "../../ui/layers";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import Skeleton from "../Skeleton.svelte";

  let {
    open = false,
    repoPath,
    runId,
    initialJobId = null,
    title = "",
    subtitle = "",
    runUrl = "",
    cacheKey = "",
    prNumber = null,
    onClose,
  }: {
    open: boolean;
    repoPath: string;
    runId: number | null;
    initialJobId?: number | null;
    title?: string;
    subtitle?: string;
    runUrl?: string;
    /** Cache invalidation token (e.g. PR `head_oid` or run `updated_at`). */
    cacheKey?: string;
    prNumber?: number | null;
    onClose: () => void;
  } = $props();

  let jobsData = $state<WorkflowRunJobs | null>(null);
  let jobsLoading = $state(false);
  let jobsError = $state<string | null>(null);

  let selectedJobId = $state<number | null>(null);
  let logData = $state<WorkflowJobLog | null>(null);
  let logLoading = $state(false);
  let logError = $state<string | null>(null);
  let forcedLogJobId = $state<number | null>(null);

  let searchQuery = $state("");
  let matchesOnly = $state(false);
  let sendingToAgent = $state(false);

  let closeButton = $state<HTMLButtonElement | undefined>(undefined);
  let jobsGuard: AsyncGuard | null = null;
  let logGuard: AsyncGuard | null = null;

  const selectedJob = $derived<WorkflowJobInfo | null>(
    jobsData?.jobs.find((job) => job.id === selectedJobId) ?? null,
  );

  const calmNotice = $derived<string | null>(
    selectedJob && forcedLogJobId !== selectedJob.id ? nonFailedJobNotice(selectedJob) : null,
  );

  const filteredLog = $derived(filterLogLines(logData?.content ?? "", searchQuery));

  const visibleLogLines = $derived(
    matchesOnly && searchQuery.trim().length > 0
      ? filteredLog.lines.filter((line) => line.matched)
      : filteredLog.lines,
  );

  const canSendFailure = $derived(
    Boolean(selectedJob && runId && (selectedJob.outcome === "failed" || Boolean(logData?.content.trim()))),
  );

  function failureCopy(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function pickDefaultJob(jobs: WorkflowJobInfo[], preferredId: number | null): number | null {
    if (preferredId && jobs.some((job) => job.id === preferredId)) return preferredId;
    const firstFailed = jobs.find((job) => job.outcome === "failed");
    if (firstFailed) return firstFailed.id;
    return jobs[0]?.id ?? null;
  }

  async function loadJobs(force = false) {
    if (!open || !runId || !repoPath) return;
    const key = runJobsCacheKey(repoPath, runId, cacheKey);
    if (!force) {
      const cached = runJobsCache.get(key);
      if (cached) {
        jobsData = cached;
        jobsError = null;
        selectedJobId = pickDefaultJob(cached.jobs, initialJobId);
        return;
      }
    } else {
      runJobsCache.delete(key);
    }

    jobsGuard?.cancel();
    const guard = createAsyncGuard();
    jobsGuard = guard;
    jobsLoading = true;
    jobsError = null;
    try {
      const next = await invoke<WorkflowRunJobs>("cmd_github_run_jobs", {
        repoPath,
        runId,
      });
      if (!guard.isLive()) return;
      runJobsCache.set(key, next);
      jobsData = next;
      selectedJobId = pickDefaultJob(next.jobs, initialJobId);
    } catch (error) {
      if (guard.isLive()) {
        jobsError = failureCopy("load", `jobs for run #${runId}`, error);
      }
    } finally {
      if (guard.isLive()) jobsLoading = false;
    }
  }

  async function loadJobLog(job: WorkflowJobInfo, force = false) {
    if (!open || !repoPath) return;
    const key = jobLogCacheKey(repoPath, job.id, cacheKey);
    if (!force) {
      const cached = jobLogCache.get(key);
      if (cached) {
        logData = cached;
        logError = null;
        return;
      }
    } else {
      jobLogCache.delete(key);
    }

    logGuard?.cancel();
    const guard = createAsyncGuard();
    logGuard = guard;
    logLoading = true;
    logError = null;
    try {
      const next = await invoke<WorkflowJobLog>("cmd_github_job_log", {
        repoPath,
        jobId: job.id,
      });
      if (!guard.isLive()) return;
      jobLogCache.set(key, next);
      logData = next;
    } catch (error) {
      if (guard.isLive()) {
        logError = failureCopy("load", `logs for ${job.name}`, error);
      }
    } finally {
      if (guard.isLive()) logLoading = false;
    }
  }

  function selectJob(job: WorkflowJobInfo) {
    selectedJobId = job.id;
    forcedLogJobId = null;
    logData = null;
    logError = null;
    searchQuery = "";
    matchesOnly = false;
  }

  function refreshAll() {
    if (selectedJob) {
      jobLogCache.delete(jobLogCacheKey(repoPath, selectedJob.id, cacheKey));
    }
    logData = null;
    logError = null;
    void loadJobs(true);
  }

  async function sendFailure(target: "terminal" | "mavi") {
    if (!selectedJob || !runId || sendingToAgent) return;
    sendingToAgent = true;
    try {
      const payload = formatCiFailureForAgent({
        runId,
        runTitle: title,
        job: selectedJob,
        logContent: logData?.content ?? "",
        searchQuery,
        prNumber,
      });
      if (target === "mavi") {
        composeMaviThread(payload);
        toastStore.success(`Opened Mavi composer with failure context from ${selectedJob.name}.`);
      } else {
        const sent = await sendToAgentFromPage(payload, repoPath);
        if (sent) {
          toastStore.success(`Sent failure context from ${selectedJob.name} to agent.`);
        }
      }
    } finally {
      sendingToAgent = false;
    }
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.stopPropagation();
      event.preventDefault();
      onClose();
    }
  }

  $effect(() => {
    if (open && runId) {
      jobsData = null;
      jobsError = null;
      selectedJobId = initialJobId;
      logData = null;
      logError = null;
      forcedLogJobId = null;
      searchQuery = "";
      matchesOnly = false;
      void loadJobs(false);
    } else {
      jobsGuard?.cancel();
      logGuard?.cancel();
    }
    return () => {
      jobsGuard?.cancel();
      logGuard?.cancel();
    };
  });

  $effect(() => {
    const job = selectedJob;
    if (!open || !job) return;
    if (job.outcome === "failed" || forcedLogJobId === job.id) {
      void loadJobLog(job, false);
    } else {
      logGuard?.cancel();
      logLoading = false;
      logData = null;
      logError = null;
    }
  });
</script>

{#snippet outcomeIcon(outcome: RunOutcome)}
  {#if outcome === "passed"}
    <CheckCircle2 size={14} class="text-ok shrink-0" />
  {:else if outcome === "failed"}
    <XCircle size={14} class="text-danger shrink-0" />
  {:else if outcome === "in_flight"}
    <LoaderCircle size={14} class="text-accent animate-spin shrink-0" />
  {:else if outcome === "cancelled"}
    <Ban size={14} class="text-textMuted shrink-0" />
  {:else if outcome === "needs_person"}
    <AlertCircle size={14} class="text-warn shrink-0" />
  {:else}
    <CircleDashed size={14} class="text-textMuted shrink-0" />
  {/if}
{/snippet}

{#if open && runId}
  <div
    use:portal
    class="fixed inset-0 flex justify-end gp-scrim bg-black/50"
    style="z-index:{LAYERS.PROMPT}"
    role="presentation"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    onclick={(event) => {
      if (event.target === event.currentTarget) onClose();
    }}
  >
    <div
      class="flex h-full w-full max-w-4xl flex-col bg-surface shadow-float text-xs"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      role="dialog"
      aria-modal="true"
      aria-label={title ? `Inspect CI run ${title}` : `Inspect CI run #${runId}`}
      tabindex="-1"
      onkeydown={onKeydown}
      use:trapFocus={{ initial: () => closeButton }}
      data-testid="run-inspector-drawer"
    >
      <header class="flex items-start justify-between gap-3 bg-surface px-4 py-3 shrink-0">
        <div class="min-w-0">
          <div class="flex items-center gap-2">
            <h2 class="truncate text-sm font-semibold text-textPrimary">
              {title || `Workflow Run #${runId}`}
            </h2>
            <span class="gp-chip font-mono" data-tone="neutral">#{runId}</span>
          </div>
          {#if subtitle}
            <p class="mt-0.5 truncate text-meta text-textMuted font-mono">{subtitle}</p>
          {/if}
        </div>
        <div class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="gp-icon-btn"
            title="Refresh jobs and logs"
            aria-label="Refresh jobs and logs"
            disabled={jobsLoading}
            onclick={refreshAll}
            data-testid="run-inspector-refresh"
          >
            <RefreshCw size={14} class={jobsLoading ? "animate-spin" : ""} />
          </button>
          {#if runUrl}
            <button
              type="button"
              class="gp-icon-btn"
              title="Open run on GitHub"
              aria-label="Open run on GitHub"
              onclick={() => void openExternal(runUrl)}
            >
              <ExternalLink size={14} />
            </button>
          {/if}
          <button
            bind:this={closeButton}
            type="button"
            class="gp-icon-btn"
            aria-label="Close run inspector"
            onclick={onClose}
            data-testid="run-inspector-close"
          >
            <X size={15} />
          </button>
        </div>
      </header>

      <div class="grid min-h-0 flex-1 grid-cols-1 md:grid-cols-[minmax(250px,320px)_1fr] gap-3 p-3 pt-0">
        <aside class="min-h-0 overflow-y-auto rounded-xl bg-background/50 p-3 space-y-2" aria-label="Workflow jobs and steps">
          <div class="flex items-center justify-between">
            <span class="gp-label">Jobs</span>
            {#if jobsData}
              <span class="gp-chip" data-kind="count" data-tone="neutral">{jobsData.jobs.length}</span>
            {/if}
          </div>

          {#if jobsLoading && !jobsData}
            <Skeleton variant="text" count={4} />
          {:else if jobsError}
            <div class="gp-notice" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1">{jobsError}</span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadJobs(true)}>Try again</button>
            </div>
          {:else if !jobsData || jobsData.jobs.length === 0}
            <div class="rounded-lg border border-edge bg-surface/60 p-3 text-meta text-textMuted">
              No jobs reported for this workflow run yet.
            </div>
          {:else}
            <div class="space-y-1.5" data-testid="run-inspector-jobs-list">
              {#each jobsData.jobs as job (job.id)}
                {@const isSelected = job.id === selectedJobId}
                {@const duration = formatDuration(job.started_at, job.completed_at)}
                <div class="rounded-xl border transition-colors {isSelected ? 'border-accent/65 bg-accent/10' : 'border-edge bg-surface/70 hover:border-accent/35'}">
                  <button
                    type="button"
                    class="flex w-full items-start gap-2 px-2.5 py-2 text-left"
                    aria-pressed={isSelected}
                    onclick={() => selectJob(job)}
                    data-testid="run-inspector-job-btn"
                  >
                    <span class="mt-0.5">{@render outcomeIcon(job.outcome)}</span>
                    <span class="min-w-0 flex-1">
                      <span class="block truncate font-medium text-textPrimary">{job.name}</span>
                      <span class="mt-0.5 flex flex-wrap items-center gap-1.5 text-micro text-textMuted font-mono">
                        <span>{outcomeStatusLabel(job.outcome, job.status, job.conclusion)}</span>
                        {#if job.steps.length > 0}
                          <span>· {job.steps.length} step{job.steps.length === 1 ? "" : "s"}</span>
                        {/if}
                        {#if duration}
                          <span>· {duration}</span>
                        {/if}
                      </span>
                    </span>
                  </button>

                  {#if isSelected && job.steps.length > 0}
                    <ol class="px-2.5 pb-2 pt-1 space-y-1" data-testid="run-inspector-steps-list">
                      {#each job.steps as step (step.number)}
                        {@const stepDuration = formatDuration(step.started_at, step.completed_at)}
                        <li class="flex items-center gap-2 rounded-md px-1.5 py-1 text-micro {step.outcome === 'failed' ? 'bg-danger/10 text-danger' : 'text-textMuted'}">
                          {@render outcomeIcon(step.outcome)}
                          <span class="font-mono text-textMuted/80 shrink-0">{step.number}.</span>
                          <span class="min-w-0 flex-1 truncate {step.outcome === 'failed' ? 'font-medium text-danger' : 'text-textPrimary/90'}">{step.name}</span>
                          {#if stepDuration}
                            <span class="font-mono text-textMuted shrink-0">{stepDuration}</span>
                          {/if}
                        </li>
                      {/each}
                    </ol>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        </aside>

        <section class="flex min-h-0 flex-col rounded-xl bg-background/50 overflow-hidden" aria-label="Job failure log">
          {#if !selectedJob}
            <div class="flex flex-1 items-center justify-center p-6 text-meta text-textMuted">
              Select a job to inspect its steps and failure logs.
            </div>
          {:else}
            <div class="flex flex-wrap items-center justify-between gap-2 bg-surface/60 px-4 py-2.5 shrink-0">
              <div class="flex min-w-0 items-center gap-2">
                {@render outcomeIcon(selectedJob.outcome)}
                <span class="truncate font-medium text-textPrimary">{selectedJob.name}</span>
                <span class="gp-chip" data-tone={outcomeTone(selectedJob.outcome)}>
                  {outcomeStatusLabel(selectedJob.outcome, selectedJob.status, selectedJob.conclusion)}
                </span>
              </div>
              <div class="flex items-center gap-1.5 shrink-0">
                {#if canSendFailure}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={sendingToAgent}
                    onclick={() => void sendFailure("terminal")}
                    data-testid="run-inspector-send-agent"
                  >
                    <Terminal size={12} />
                    <span>Send failure to agent</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={sendingToAgent}
                    onclick={() => void sendFailure("mavi")}
                    data-testid="run-inspector-send-mavi"
                  >
                    <Bot size={12} />
                    <span>Send to Mavi</span>
                  </button>
                {/if}
                {#if selectedJob.url}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    title="Open job on GitHub"
                    aria-label={`Open job ${selectedJob.name} on GitHub`}
                    onclick={() => void openExternal(selectedJob.url)}
                  >
                    <ExternalLink size={13} />
                  </button>
                {/if}
              </div>
            </div>

            {#if calmNotice}
              <div class="p-4 space-y-2" data-testid="run-inspector-calm-notice">
                <div class="gp-notice" data-tone="neutral" role="status">
                  <span class="min-w-0 flex-1">{calmNotice}</span>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    onclick={() => {
                      forcedLogJobId = selectedJob.id;
                    }}
                  >Check failed logs</button>
                </div>
              </div>
            {:else if logLoading && !logData}
              <div class="p-4">
                <Skeleton variant="text" count={6} />
              </div>
            {:else if logError}
              <div class="p-4">
                <div class="gp-notice" data-tone="danger" role="alert">
                  <span class="min-w-0 flex-1">{logError}</span>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    onclick={() => void loadJobLog(selectedJob, true)}
                  >Try again</button>
                </div>
              </div>
            {:else if logData && logData.notice && !logData.content}
              <div class="p-4" data-testid="run-inspector-log-notice">
                <div class="gp-notice" data-tone="neutral" role="status">
                  <span>{logData.notice}</span>
                </div>
              </div>
            {:else if logData}
              <div class="flex flex-wrap items-center gap-2 bg-surface/40 px-4 py-2 shrink-0">
                <div class="relative flex-1 min-w-44">
                  <Search size={13} class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted" />
                  <input
                    type="search"
                    class="gp-field w-full pl-8! py-1! text-micro font-mono"
                    placeholder="Search failure log…"
                    aria-label="Search job failure log"
                    bind:value={searchQuery}
                    data-testid="run-inspector-log-search"
                  />
                </div>
                {#if searchQuery.trim()}
                  <span class="gp-chip font-mono" data-tone={filteredLog.matchCount > 0 ? "accent" : "neutral"} data-testid="run-inspector-match-count">
                    {filteredLog.matchCount} match{filteredLog.matchCount === 1 ? "" : "es"}
                  </span>
                  <button
                    type="button"
                    class="gp-chip cursor-pointer"
                    data-tone={matchesOnly ? "accent" : "neutral"}
                    aria-pressed={matchesOnly}
                    onclick={() => (matchesOnly = !matchesOnly)}
                  >
                    Matches only
                  </button>
                {/if}
                <span class="text-micro text-textMuted font-mono ml-auto">
                  {filteredLog.totalLines} lines
                </span>
              </div>

              {#if logData.truncated}
                <div class="bg-warn/10 px-4 py-1.5 text-micro text-warn shrink-0">
                  Showing the tail of the failure log ({formatBytes(logData.content.length)} of {formatBytes(logData.total_bytes)}) to keep the inspector responsive.
                </div>
              {/if}

              <div class="min-h-0 flex-1 overflow-auto p-3 font-mono text-micro leading-relaxed" data-testid="run-inspector-log-viewer">
                {#if visibleLogLines.length === 0}
                  <div class="p-3 text-textMuted">No lines match "{searchQuery.trim()}".</div>
                {:else}
                  {#each visibleLogLines as line (line.lineNumber)}
                    <div class="flex gap-3 rounded px-1.5 py-0.5 {line.matched ? 'bg-accent/20 text-textPrimary' : 'text-textPrimary/90'}">
                      <span class="w-10 shrink-0 select-none text-right text-textMuted/70">{line.lineNumber}</span>
                      <span class="min-w-0 flex-1 whitespace-pre-wrap break-all">{line.text}</span>
                    </div>
                  {/each}
                {/if}
              </div>
            {/if}
          {/if}
        </section>
      </div>
    </div>
  </div>
{/if}
