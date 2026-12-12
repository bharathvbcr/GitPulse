<script lang="ts">
  /**
   * On-demand jobs, failed steps, and bounded failed log viewer for one GitHub
   * Actions workflow run. Mounted only when a user expands a PR check or an
   * Actions run row so background views never spend GitHub API rate limit.
   */
  import {
    AlertCircle,
    Bot,
    CircleCheck,
    CircleDot,
    CircleX,
    ExternalLink,
    LoaderCircle,
    RotateCcw,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { openExternal } from "../../desktop/openExternal";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import Skeleton from "../Skeleton.svelte";
  import type {
    WorkflowJobInfo,
    WorkflowRunFailedLogReport,
    WorkflowRunJobsReport,
  } from "../../github/types";
  import {
    checkStatusLabel,
    dispatchCiFailureToAgent,
    failedStepsOfJob,
    isJobFailed,
    stripAnsiAndControls,
  } from "../../github/ciAgentPrompt";

  let {
    repoPath,
    runId,
    workflowName = "",
    checkName = "",
    branch = "",
    headSha = "",
    url = "",
    prNumber,
    prTitle = "",
    expectFailure = false,
    compact = false,
    agentButtonLabel = "Send to agent",
    canRerun = false,
    rerunning = false,
    onRerun,
  }: {
    repoPath: string;
    runId: number;
    workflowName?: string;
    checkName?: string;
    branch?: string;
    headSha?: string;
    url?: string;
    prNumber?: number;
    prTitle?: string;
    /** When true, fetch failed logs even if jobs list is empty or still settling. */
    expectFailure?: boolean;
    /** Tighter density for the right-rail Actions run cards. */
    compact?: boolean;
    agentButtonLabel?: string;
    canRerun?: boolean;
    rerunning?: boolean;
    onRerun?: () => void;
  } = $props();

  let jobsReport = $state<WorkflowRunJobsReport | null>(null);
  let jobsLoading = $state(false);
  let jobsError = $state<string | null>(null);

  let logReport = $state<WorkflowRunFailedLogReport | null>(null);
  let logLoading = $state(false);
  let logError = $state<string | null>(null);

  let sendingTarget = $state<"terminal" | "mavi" | null>(null);
  let guard: AsyncGuard | null = null;

  function failureText(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  /** Picks the job matching `checkName` when expanded from a specific PR check. */
  const matchedJobs = $derived.by<WorkflowJobInfo[]>(() => {
    const all = jobsReport?.jobs ?? [];
    if (!checkName.trim() || all.length <= 1) return all;
    const needle = checkName.trim().toLowerCase();
    const exact = all.filter((j) => j.name.trim().toLowerCase() === needle);
    if (exact.length > 0) return exact;
    const partial = all.filter((j) => j.name.trim().toLowerCase().includes(needle));
    return partial.length > 0 ? partial : all;
  });

  const failedJobs = $derived(matchedJobs.filter((j) => isJobFailed(j)));
  const failedSteps = $derived(
    failedJobs.flatMap((job) =>
      failedStepsOfJob(job).map((step) => ({ jobName: job.name, stepName: step.name, number: step.number })),
    ),
  );
  const hasFailure = $derived(expectFailure || failedJobs.length > 0);
  const cleanLog = $derived(stripAnsiAndControls(logReport?.log ?? "").trim());
  const externalUrl = $derived(failedJobs[0]?.url || matchedJobs[0]?.url || url);

  async function loadDetails() {
    guard?.cancel();
    const current = createAsyncGuard();
    guard = current;
    jobsLoading = true;
    jobsError = null;
    logReport = null;
    logError = null;
    logLoading = false;

    let fetchedJobs: WorkflowJobInfo[] = [];
    try {
      const report = await invoke<WorkflowRunJobsReport>("cmd_github_run_jobs", {
        repoPath,
        runId,
      });
      if (!current.isLive()) return;
      jobsReport = report;
      if (!report.available) {
        jobsError = report.error || "Could not load workflow job details.";
      } else {
        fetchedJobs = report.jobs;
      }
    } catch (error) {
      if (!current.isLive()) return;
      jobsError = failureText("load", "workflow jobs", error);
    } finally {
      if (current.isLive()) jobsLoading = false;
    }

    // Determine whether to fetch failed logs: only when the run/check failed.
    const needle = checkName.trim().toLowerCase();
    const scopedJobs = needle
      ? fetchedJobs.filter((j) => j.name.trim().toLowerCase() === needle)
      : [];
    const targetJobs = scopedJobs.length > 0 ? scopedJobs : fetchedJobs;
    const targetFailedJob = targetJobs.find((j) => isJobFailed(j));
    const shouldFetchLog = expectFailure || targetFailedJob !== undefined;

    if (!shouldFetchLog || !current.isLive()) return;

    logLoading = true;
    try {
      const jobId = scopedJobs.length === 1 && targetFailedJob ? targetFailedJob.id : undefined;
      const report = await invoke<WorkflowRunFailedLogReport>("cmd_github_run_failed_log", {
        repoPath,
        runId,
        ...(jobId ? { jobId } : {}),
      });
      if (!current.isLive()) return;
      logReport = report;
      if (!report.available) {
        logError = report.error || "Failed logs are unavailable or have expired.";
      }
    } catch (error) {
      if (!current.isLive()) return;
      logError = failureText("load", "failed workflow logs", error);
    } finally {
      if (current.isLive()) logLoading = false;
    }
  }

  $effect(() => {
    void `${repoPath}:${runId}:${checkName}`;
    void loadDetails();
    return () => guard?.cancel();
  });

  async function dispatch(target: "terminal" | "mavi") {
    if (sendingTarget) return;
    sendingTarget = target;
    try {
      const jobName = failedJobs[0]?.name || matchedJobs[0]?.name || undefined;
      const stepNames = failedSteps.map((s) => s.stepName);
      const res = await dispatchCiFailureToAgent(
        {
          prNumber,
          prTitle,
          workflowName,
          checkName,
          jobName,
          branch,
          headSha,
          failedSteps: stepNames,
          url: externalUrl,
          logTail: cleanLog,
        },
        { target, checkout: repoPath },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? "Opened Mavi composer with CI failure details."
            : "Sent CI failure details to agent.",
        );
      }
    } finally {
      sendingTarget = null;
    }
  }
</script>

<div class="space-y-2.5 rounded-lg bg-background/50 p-2.5 text-xs" data-testid="run-failure-detail">
  {#if jobsLoading}
    <Skeleton variant="text" count={2} />
  {:else if jobsError}
    <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{jobsError}</span>
      <div class="flex items-center gap-1.5 shrink-0">
        <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadDetails()}>
          Try again
        </button>
        {#if externalUrl}
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void openExternal(externalUrl)}>
            Open workflow run
          </button>
        {/if}
      </div>
    </div>
  {:else if matchedJobs.length > 0}
    <div class="space-y-1.5">
      {#each matchedJobs as job (job.id || job.name)}
        {@const jobFailed = isJobFailed(job)}
        {@const jobFailedSteps = failedStepsOfJob(job)}
        <div class="space-y-1">
          <div class="flex items-center justify-between gap-2 text-micro font-mono">
            <div class="flex items-center gap-1.5 min-w-0">
              {#if jobFailed}
                <CircleX size={13} class="text-danger shrink-0" />
              {:else if (job.conclusion || "").toUpperCase() === "SUCCESS"}
                <CircleCheck size={13} class="text-ok shrink-0" />
              {:else if (job.status || "").toUpperCase() === "IN_PROGRESS" || (job.status || "").toUpperCase() === "QUEUED"}
                <LoaderCircle size={13} class="text-warn animate-spin shrink-0" />
              {:else}
                <CircleDot size={13} class="text-textMuted shrink-0" />
              {/if}
              <span class="truncate text-textPrimary font-medium">
                {#if compact}<span class="text-textMuted font-normal">Job: </span>{/if}{job.name}
              </span>
            </div>
            <span class={jobFailed ? "text-danger shrink-0" : (job.conclusion || "").toUpperCase() === "SUCCESS" ? "text-ok shrink-0" : "text-textMuted shrink-0"}>
              {checkStatusLabel(job)}
            </span>
          </div>
          {#if jobFailedSteps.length > 0}
            <div class="pl-5 space-y-0.5">
              {#each jobFailedSteps as step (`${job.id}:${step.number}:${step.name}`)}
                <div class="flex items-center gap-1.5 text-micro font-mono text-danger">
                  <AlertCircle size={12} class="shrink-0" />
                  <span class="truncate">Step failed: {step.name}</span>
                </div>
              {/each}
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}

  {#if hasFailure}
    {#if logLoading}
      <Skeleton variant="text" count={3} />
    {:else if logError}
      <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="danger" role="alert">
        <span class="min-w-0 flex-1">{logError}</span>
        <div class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadDetails()}>
            Try again
          </button>
          {#if externalUrl}
            <button type="button" class="gp-btn" data-size="sm" onclick={() => void openExternal(externalUrl)}>
              Open workflow run
            </button>
          {/if}
        </div>
      </div>
    {:else if cleanLog}
      <div class="space-y-1">
        <pre
          class="{compact ? 'max-h-36' : 'max-h-56'} overflow-auto rounded-lg border border-edge bg-background/85 p-2.5 font-mono text-micro leading-relaxed text-textPrimary/90 whitespace-pre-wrap break-words select-text"
          data-testid="failed-log-output"
        >{cleanLog}</pre>
        {#if logReport?.truncated}
          <div class="text-micro text-textMuted font-mono">
            Showing the last 64 KiB of {Math.round((logReport.total_bytes || 0) / 1024)} KiB of failed logs.
          </div>
        {/if}
      </div>
    {:else if logReport && logReport.available}
      <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="unknown" role="status">
        <span class="min-w-0 flex-1">No failed log output was returned by GitHub (logs may have expired).</span>
        <div class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadDetails()}>
            Try again
          </button>
          {#if externalUrl}
            <button type="button" class="gp-btn" data-size="sm" onclick={() => void openExternal(externalUrl)}>
              Open workflow run
            </button>
          {/if}
        </div>
      </div>
    {/if}
  {/if}

  <div class="flex flex-wrap items-center justify-between gap-2 pt-0.5">
    <div class="flex flex-wrap items-center gap-1.5">
      {#if hasFailure}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={sendingTarget !== null}
          data-testid="ci-send-to-agent"
          onclick={() => void dispatch("terminal")}
        >
          <Bot size={13} />
          <span>{agentButtonLabel}</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sendingTarget !== null}
          data-testid="ci-send-to-mavi"
          onclick={() => void dispatch("mavi")}
        >
          <span>Send to Mavi</span>
        </button>
      {/if}
      {#if canRerun && onRerun}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={rerunning}
          onclick={onRerun}
        >
          <RotateCcw size={12} />
          <span>{rerunning ? "Re-running…" : "Re-run"}</span>
        </button>
      {/if}
    </div>
    {#if externalUrl}
      <button
        type="button"
        class="gp-icon-btn"
        title="Open workflow run"
        aria-label="Open workflow run on GitHub"
        onclick={() => void openExternal(externalUrl)}
      >
        <ExternalLink size={13} />
      </button>
    {/if}
  </div>
</div>
