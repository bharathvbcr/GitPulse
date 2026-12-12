<script lang="ts">
  /**
   * Shared right-side split-pane CI Diagnosis Drawer.
   *
   * Mounted from both `PullRequestDetail.svelte` (PR status checks) and
   * `GitHubPanel.svelte` (Actions workflow runs). Provides:
   * - Filtered job-and-step tree (and PR check switcher) on the left pane
   * - Virtualized, searchable, ANSI-stripped monospace log viewer on the right
   * - Direct "Jump to first error" navigation and click/Shift-click line selection
   * - Branch-aware workbench agent routing via `SendToAgent.svelte` with
   *   `sendToAgentFromPage` (Terminal) and `composeMaviThread` (Mavi) fallbacks
   */
  import { untrack } from "svelte";
  import {
    AlertCircle,
    ArrowDown,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    ChevronUp,
    Clock,
    ExternalLink,
    LoaderCircle,
    RotateCcw,
    Search,
    Terminal,
    X,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { openExternal } from "../../desktop/openExternal";
  import { shortHash } from "../../format";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { toastStore } from "../../stores/toastStore";
  import { LAYERS } from "../../ui/layers";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { AGENT_MESSAGE_MAX_BYTES } from "../../workbench/sendToAgent";
  import type { TaskRun } from "../../workbench/client";
  import type {
    CiJobLogReport,
    CiLogLine,
    PullRequestCheckEntry,
    WorkflowJobInfo,
    WorkflowRunJobsReport,
  } from "../../github/types";
  import {
    buildCiAttentionSignal,
    buildCiDiagnosisPrompt,
    classifyCheckTone,
    findMatchingLineIndices,
    formatStepDuration,
    isCheckFailed,
    isJobFailed,
    resolveWorkbenchRunForBranch,
    splitSearchSegments,
    type CheckTone,
  } from "../../github/ciDiagnosis";
  import VirtualList from "../VirtualList.svelte";
  import SendToAgent from "../SendToAgent.svelte";
  import Skeleton from "../Skeleton.svelte";

  const LOG_ROW_HEIGHT = 22;

  let {
    open,
    repoPath,
    mode,
    title,
    branch = "",
    headSha = "",
    externalUrl = "",
    runId = null,
    checks = [],
    onClose,
    onRerun,
  }: {
    open: boolean;
    repoPath: string;
    mode: "pr" | "run";
    title: string;
    branch?: string;
    headSha?: string;
    externalUrl?: string;
    runId?: number | null;
    checks?: PullRequestCheckEntry[];
    onClose: () => void;
    onRerun?: (runId: number) => void | Promise<void>;
  } = $props();

  let filterMode = $state<"failed" | "all">("failed");
  let selectedCheckIndex = $state(0);
  let jobsReport = $state<WorkflowRunJobsReport | null>(null);
  let jobsLoading = $state(false);
  let jobsError = $state<string | null>(null);
  let selectedJobId = $state<number | null>(null);
  let expandedJobIds = $state<Record<number, boolean>>({});
  let selectedStepName = $state<string | null>(null);

  let logReport = $state<CiJobLogReport | null>(null);
  let logLoading = $state(false);
  let logError = $state<string | null>(null);
  let logScrollTop = $state(0);

  let searchQuery = $state("");
  let activeMatchIdx = $state(0);
  let activeErrorIdx = $state(0);

  let selectedLineNumbers = $state<number[]>([]);
  let anchorLineNumber = $state<number | null>(null);

  let note = $state("");
  let rerunning = $state(false);
  let sendingFallback = $state(false);
  let matchedRun = $state<TaskRun | null>(null);

  let jobsGuard: AsyncGuard | null = null;
  let logGuard: AsyncGuard | null = null;
  let runLookupGuard: AsyncGuard | null = null;

  const selectedCheck = $derived(
    mode === "pr" && checks.length > 0 ? (checks[selectedCheckIndex] ?? checks[0] ?? null) : null,
  );

  const activeRunId = $derived(
    mode === "run" ? runId : (selectedCheck?.run_id ?? runId ?? null),
  );

  const activeExternalUrl = $derived(
    selectedCheck?.details_url ||
      jobsReport?.jobs.find((j) => j.id === selectedJobId)?.url ||
      externalUrl,
  );

  const failedChecksCount = $derived(checks.filter((c) => isCheckFailed(c)).length);
  const visibleChecks = $derived(
    filterMode === "failed" && failedChecksCount > 0
      ? checks
          .map((check, idx) => ({ check, idx }))
          .filter(({ check }) => isCheckFailed(check))
      : checks.map((check, idx) => ({ check, idx })),
  );

  const allJobs = $derived(jobsReport?.jobs ?? []);
  const failedJobsCount = $derived(allJobs.filter((j) => isJobFailed(j)).length);
  const visibleJobs = $derived(
    filterMode === "failed" && failedJobsCount > 0
      ? allJobs.filter((j) => isJobFailed(j))
      : allJobs,
  );

  const filterFailedCount = $derived(
    mode === "pr" && checks.length > 0 ? failedChecksCount : failedJobsCount,
  );
  const filterAllCount = $derived(
    mode === "pr" && checks.length > 0 ? checks.length : allJobs.length,
  );

  const activeJob = $derived(
    allJobs.find((j) => j.id === selectedJobId) ?? allJobs[0] ?? null,
  );

  const flatLines = $derived<CiLogLine[]>(
    logReport ? logReport.steps.flatMap((step) => step.lines) : [],
  );

  const matchIndices = $derived(findMatchingLineIndices(flatLines, searchQuery));
  const errorLineNumbers = $derived(logReport?.error_line_numbers ?? []);

  const selectedLineSet = $derived(new Set(selectedLineNumbers));
  const selectedLines = $derived(
    selectedLineNumbers.length === 0
      ? []
      : flatLines.filter((line) => selectedLineSet.has(line.line_number)),
  );

  const headerTone = $derived<CheckTone>(
    filterFailedCount > 0
      ? "failed"
      : activeJob
        ? classifyCheckTone(activeJob.status, activeJob.conclusion)
        : selectedCheck
          ? classifyCheckTone(selectedCheck.status, selectedCheck.conclusion, selectedCheck.state)
          : "neutral",
  );

  const promptResult = $derived(
    buildCiDiagnosisPrompt({
      workflowOrCheck: selectedCheck?.workflow_name || selectedCheck?.name || title,
      jobName: activeJob?.name || selectedCheck?.name,
      stepName: selectedStepName ?? undefined,
      branch,
      headSha,
      url: activeExternalUrl,
      selectedLines,
      note,
      maxBytes: AGENT_MESSAGE_MAX_BYTES,
    }),
  );

  const ciSignal = $derived(
    buildCiAttentionSignal({
      runId: activeRunId,
      workflow: selectedCheck?.workflow_name || selectedCheck?.name || title,
      conclusion: activeJob?.conclusion || selectedCheck?.conclusion || selectedCheck?.state || "failure",
      branch,
      url: activeExternalUrl,
      headSha,
    }),
  );

  const sendToAgentContext = $derived(
    buildCiDiagnosisPrompt({
      workflowOrCheck: selectedCheck?.workflow_name || selectedCheck?.name || title,
      jobName: activeJob?.name || selectedCheck?.name,
      stepName: selectedStepName ?? undefined,
      branch,
      headSha,
      url: activeExternalUrl,
      selectedLines,
      note,
      // Reserve headroom for SendToAgent's signal header + user note.
      maxBytes: AGENT_MESSAGE_MAX_BYTES - 1024,
    }).text,
  );

  function scrollToLineIndex(index: number) {
    if (index < 0) return;
    logScrollTop = Math.max(0, (index - 4) * LOG_ROW_HEIGHT);
  }

  function jumpToError(stepIndex?: number) {
    if (errorLineNumbers.length === 0) return;
    const targetIdx = stepIndex ?? activeErrorIdx % errorLineNumbers.length;
    const lineNum = errorLineNumbers[targetIdx];
    const rowIdx = flatLines.findIndex((l) => l.line_number === lineNum);
    if (rowIdx >= 0) {
      scrollToLineIndex(rowIdx);
      activeErrorIdx = (targetIdx + 1) % errorLineNumbers.length;
    }
  }

  function stepSearchMatch(delta: 1 | -1) {
    if (matchIndices.length === 0) return;
    const next = (activeMatchIdx + delta + matchIndices.length) % matchIndices.length;
    activeMatchIdx = next;
    scrollToLineIndex(matchIndices[next]);
  }

  function selectStep(stepName: string) {
    selectedStepName = stepName;
    if (!logReport) return;
    const lower = stepName.trim().toLowerCase();
    const matchedStep =
      logReport.steps.find((s) => s.name.trim().toLowerCase() === lower) ??
      logReport.steps.find((s) => s.name.trim().toLowerCase().includes(lower));
    if (matchedStep) {
      const idx = flatLines.findIndex((l) => l.line_number === matchedStep.start_line);
      if (idx >= 0) scrollToLineIndex(idx);
    }
  }

  function onLineClick(lineNumber: number, event: MouseEvent) {
    if (event.shiftKey && anchorLineNumber !== null) {
      const lo = Math.min(anchorLineNumber, lineNumber);
      const hi = Math.max(anchorLineNumber, lineNumber);
      const range: number[] = [];
      for (const l of flatLines) {
        if (l.line_number >= lo && l.line_number <= hi) {
          range.push(l.line_number);
        }
      }
      selectedLineNumbers = range;
      return;
    }
    if (event.metaKey || event.ctrlKey) {
      const next = new Set(selectedLineNumbers);
      if (next.has(lineNumber)) next.delete(lineNumber);
      else next.add(lineNumber);
      selectedLineNumbers = [...next].sort((a, b) => a - b);
      anchorLineNumber = lineNumber;
      return;
    }
    if (selectedLineNumbers.length === 1 && selectedLineNumbers[0] === lineNumber) {
      selectedLineNumbers = [];
      anchorLineNumber = null;
    } else {
      selectedLineNumbers = [lineNumber];
      anchorLineNumber = lineNumber;
    }
  }

  async function loadJobLog(
    targetRunId: number,
    jobId: number,
    jobCompleted: boolean,
    forceRefresh = false,
  ) {
    logGuard?.cancel();
    const guard = createAsyncGuard();
    logGuard = guard;
    logLoading = true;
    logError = null;
    selectedLineNumbers = [];
    anchorLineNumber = null;
    activeErrorIdx = 0;
    try {
      const report = await invoke<CiJobLogReport>("cmd_github_run_log", {
        repoPath,
        runId: targetRunId,
        jobId,
        jobCompleted,
        forceRefresh,
      });
      if (!guard.isLive()) return;
      logReport = report;
      logError = report.error;
      logScrollTop = 0;
      if (report.error_line_numbers.length > 0) {
        const firstErr = report.error_line_numbers[0];
        const idx = report.steps
          .flatMap((s) => s.lines)
          .findIndex((l) => l.line_number === firstErr);
        if (idx >= 0) scrollToLineIndex(idx);
      }
    } catch (cause) {
      if (!guard.isLive()) return;
      logReport = null;
      logError = cause instanceof Error ? cause.message : String(cause);
    } finally {
      if (guard.isLive()) logLoading = false;
    }
  }

  async function loadRunJobs(targetRunId: number, preferredJobId: number | null) {
    jobsGuard?.cancel();
    const guard = createAsyncGuard();
    jobsGuard = guard;
    jobsLoading = true;
    jobsError = null;
    try {
      const report = await invoke<WorkflowRunJobsReport>("cmd_github_run_jobs", {
        repoPath,
        runId: targetRunId,
      });
      if (!guard.isLive()) return;
      jobsReport = report;
      if (!report.available) {
        jobsError = report.error || "Could not load workflow jobs.";
        return;
      }
      const nextExpanded: Record<number, boolean> = {};
      for (const job of report.jobs) {
        nextExpanded[job.id] = isJobFailed(job) || report.jobs.length === 1;
      }
      expandedJobIds = nextExpanded;

      const chosen =
        (preferredJobId ? report.jobs.find((j) => j.id === preferredJobId) : null) ??
        report.jobs.find((j) => isJobFailed(j)) ??
        report.jobs[0] ??
        null;

      if (chosen) {
        selectedJobId = chosen.id;
        expandedJobIds = { ...expandedJobIds, [chosen.id]: true };
        const failedStep = chosen.steps.find(
          (s) => classifyCheckTone(s.status, s.conclusion) === "failed",
        );
        selectedStepName = failedStep?.name ?? chosen.steps[0]?.name ?? null;
        const completed = chosen.status.toLowerCase() === "completed";
        void loadJobLog(targetRunId, chosen.id, completed, false);
      } else {
        selectedJobId = null;
        logReport = null;
      }
    } catch (cause) {
      if (!guard.isLive()) return;
      jobsReport = null;
      jobsError = cause instanceof Error ? cause.message : String(cause);
    } finally {
      if (guard.isLive()) jobsLoading = false;
    }
  }

  function selectJob(job: WorkflowJobInfo) {
    selectedJobId = job.id;
    expandedJobIds = { ...expandedJobIds, [job.id]: true };
    const failedStep = job.steps.find(
      (s) => classifyCheckTone(s.status, s.conclusion) === "failed",
    );
    selectedStepName = failedStep?.name ?? job.steps[0]?.name ?? null;
    const completed = job.status.toLowerCase() === "completed";
    void loadJobLog(job.run_id, job.id, completed, false);
  }

  function toggleJobExpand(jobId: number) {
    expandedJobIds = { ...expandedJobIds, [jobId]: !expandedJobIds[jobId] };
  }

  function selectPrCheck(index: number) {
    selectedCheckIndex = index;
    const check = checks[index];
    if (!check) return;
    if (check.run_id) {
      void loadRunJobs(check.run_id, check.job_id);
    } else {
      jobsGuard?.cancel();
      logGuard?.cancel();
      jobsReport = null;
      jobsError = null;
      logReport = null;
      logError = null;
      selectedJobId = null;
      selectedStepName = null;
    }
  }

  async function handleRerun() {
    if (!activeRunId || !onRerun || rerunning) return;
    rerunning = true;
    try {
      await onRerun(activeRunId);
    } finally {
      rerunning = false;
    }
  }

  async function sendFallback(target: "terminal" | "mavi") {
    if (sendingFallback) return;
    sendingFallback = true;
    try {
      if (target === "mavi") {
        composeMaviThread(promptResult.text);
        toastStore.success("Opened Mavi composer with CI diagnosis.");
      } else {
        const ok = await sendToAgentFromPage(promptResult.text, repoPath);
        if (ok) {
          toastStore.success("Sent CI diagnosis to terminal agent.");
        }
      }
    } finally {
      sendingFallback = false;
    }
  }

  function onWindowKeydown(event: KeyboardEvent) {
    if (!open) return;
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }

  // Initialize drawer state whenever opened or target changes.
  $effect(() => {
    if (!open) {
      jobsGuard?.cancel();
      logGuard?.cancel();
      runLookupGuard?.cancel();
      return;
    }
    const targetBranch = branch;
    const targetMode = mode;
    const targetRunId = runId;
    const targetChecks = checks;

    untrack(() => {
      searchQuery = "";
      activeMatchIdx = 0;
      activeErrorIdx = 0;
      selectedLineNumbers = [];
      anchorLineNumber = null;
      note = "";

      if (targetMode === "pr" && targetChecks.length > 0) {
        const firstFailedIdx = targetChecks.findIndex((c) => isCheckFailed(c));
        filterMode = firstFailedIdx >= 0 ? "failed" : "all";
        selectedCheckIndex = firstFailedIdx >= 0 ? firstFailedIdx : 0;
        const chosen = targetChecks[selectedCheckIndex];
        if (chosen?.run_id) {
          void loadRunJobs(chosen.run_id, chosen.job_id);
        } else if (targetRunId) {
          void loadRunJobs(targetRunId, null);
        } else {
          jobsReport = null;
          logReport = null;
        }
      } else if (targetRunId) {
        filterMode = "all";
        void loadRunJobs(targetRunId, null);
      } else {
        jobsReport = null;
        logReport = null;
      }

      runLookupGuard?.cancel();
      const lookupGuard = createAsyncGuard();
      runLookupGuard = lookupGuard;
      matchedRun = null;
      if (targetBranch) {
        void resolveWorkbenchRunForBranch(targetBranch).then((found) => {
          if (lookupGuard.isLive()) matchedRun = found;
        });
      }
    });

    return () => {
      jobsGuard?.cancel();
      logGuard?.cancel();
      runLookupGuard?.cancel();
    };
  });

  // Jump to first match automatically when searchQuery changes.
  $effect(() => {
    void searchQuery;
    if (matchIndices.length > 0) {
      untrack(() => {
        activeMatchIdx = 0;
        scrollToLineIndex(matchIndices[0]);
      });
    }
  });
</script>

<svelte:window onkeydown={onWindowKeydown} />

{#if open}
  <div
    class="ci-drawer-root"
    style="z-index: {LAYERS.MODAL};"
    data-testid="ci-diagnosis-drawer"
  >
    <button
      type="button"
      class="ci-drawer-scrim"
      aria-label="Close CI diagnosis drawer"
      onclick={onClose}
    ></button>

    <div
      class="ci-drawer-panel bg-surface text-textPrimary"
      role="dialog"
      aria-modal="true"
      aria-label="CI Diagnosis"
    >
      <!-- 1. Drawer Header -->
      <header class="ci-drawer-header bg-surface">
        <div class="flex items-center gap-2 min-w-0">
          {#if headerTone === "failed"}
            <AlertCircle size={15} class="text-danger shrink-0" aria-hidden="true" />
          {:else if headerTone === "pending"}
            <LoaderCircle size={15} class="text-accent animate-spin shrink-0" aria-hidden="true" />
          {:else if headerTone === "passed"}
            <CheckCircle2 size={15} class="text-ok shrink-0" aria-hidden="true" />
          {:else}
            <Clock size={15} class="text-textMuted shrink-0" aria-hidden="true" />
          {/if}
          <h2 class="text-sm font-semibold text-textPrimary truncate">{title}</h2>
          {#if headSha}
            <span class="gp-chip font-mono shrink-0" data-tone="neutral">
              @ {shortHash(headSha)}
            </span>
          {/if}
          {#if logReport?.from_cache}
            <span
              class="gp-chip shrink-0"
              data-tone="accent"
              data-testid="ci-drawer-cached-badge"
              title="Loaded from local CI log cache without a GitHub network call"
            >
              Cached
            </span>
          {/if}
        </div>

        <div class="flex items-center gap-1.5 shrink-0">
          {#if activeRunId && onRerun}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={rerunning}
              onclick={() => void handleRerun()}
              data-testid="ci-drawer-rerun"
            >
              <RotateCcw size={12} />
              <span>{rerunning ? "Re-running…" : "Re-run failed jobs"}</span>
            </button>
          {/if}
          {#if activeExternalUrl}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => void openExternal(activeExternalUrl)}
              data-testid="ci-drawer-open-github"
            >
              <span>Open on GitHub</span>
              <ExternalLink size={12} />
            </button>
          {/if}
          <button
            type="button"
            class="gp-icon-btn"
            onclick={onClose}
            title="Close drawer"
            aria-label="Close CI diagnosis drawer"
            data-testid="ci-drawer-close"
          >
            <X size={15} />
          </button>
        </div>
      </header>

      <!-- 2. Split Body -->
      <div class="ci-drawer-body">
        <!-- Left Pane: Filter pills + Checks / Jobs / Steps Tree -->
        <aside class="ci-drawer-tree bg-background" aria-label="Checks, jobs, and steps">
          <div class="ci-tree-filters">
            <button
              type="button"
              class="gp-chip cursor-pointer"
              data-tone={filterMode === "failed" ? "accent" : "neutral"}
              aria-pressed={filterMode === "failed"}
              onclick={() => (filterMode = "failed")}
              data-testid="ci-filter-failed"
            >
              Failed only ({filterFailedCount})
            </button>
            <button
              type="button"
              class="gp-chip cursor-pointer"
              data-tone={filterMode === "all" ? "accent" : "neutral"}
              aria-pressed={filterMode === "all"}
              onclick={() => (filterMode = "all")}
              data-testid="ci-filter-all"
            >
              All ({filterAllCount})
            </button>
          </div>

          <div class="ci-tree-scroll gp-scroll">
            {#if mode === "pr" && checks.length > 0}
              <div class="space-y-1 mb-2">
                <div class="px-2 pt-1 text-micro text-textMuted font-medium">Pull request checks</div>
                {#each visibleChecks as { check, idx } (idx)}
                  {@const tone = classifyCheckTone(check.status, check.conclusion, check.state)}
                  {@const active = idx === selectedCheckIndex}
                  <button
                    type="button"
                    class="ci-tree-item"
                    class:ci-tree-item-active={active}
                    onclick={() => selectPrCheck(idx)}
                    data-testid="ci-check-item"
                  >
                    <span class="flex items-center gap-1.5 min-w-0">
                      {#if tone === "failed"}
                        <AlertCircle size={13} class="text-danger shrink-0" />
                      {:else if tone === "pending"}
                        <LoaderCircle size={13} class="text-accent animate-spin shrink-0" />
                      {:else if tone === "passed"}
                        <CheckCircle2 size={13} class="text-ok shrink-0" />
                      {:else}
                        <Clock size={13} class="text-textMuted shrink-0" />
                      {/if}
                      <span class="truncate">
                        {check.workflow_name ? `${check.workflow_name} / ` : ""}{check.name}
                      </span>
                    </span>
                    {#if formatStepDuration(check.started_at, check.completed_at)}
                      <span class="font-mono text-micro text-textMuted shrink-0">
                        {formatStepDuration(check.started_at, check.completed_at)}
                      </span>
                    {/if}
                  </button>
                {/each}
              </div>
            {/if}

            {#if jobsLoading}
              <div class="p-2">
                <Skeleton variant="text" count={4} />
              </div>
            {:else if jobsError}
              <div class="gp-notice m-2" data-tone="danger" role="alert">
                {jobsError}
              </div>
            {:else if visibleJobs.length > 0}
              <div class="space-y-1">
                {#if mode === "pr"}
                  <div class="px-2 pt-1 text-micro text-textMuted font-medium">Jobs &amp; steps</div>
                {/if}
                {#each visibleJobs as job (job.id)}
                  {@const tone = classifyCheckTone(job.status, job.conclusion)}
                  {@const expanded = Boolean(expandedJobIds[job.id])}
                  <div class="space-y-0.5">
                    <div class="ci-job-row">
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        aria-label={expanded ? `Collapse ${job.name}` : `Expand ${job.name}`}
                        onclick={() => toggleJobExpand(job.id)}
                      >
                        {#if expanded}
                          <ChevronDown size={13} />
                        {:else}
                          <ChevronRight size={13} />
                        {/if}
                      </button>
                      <button
                        type="button"
                        class="ci-tree-item flex-1"
                        class:ci-tree-item-active={selectedJobId === job.id && !selectedStepName}
                        onclick={() => selectJob(job)}
                        data-testid="ci-job-item"
                      >
                        <span class="flex items-center gap-1.5 min-w-0">
                          {#if tone === "failed"}
                            <AlertCircle size={13} class="text-danger shrink-0" />
                          {:else if tone === "pending"}
                            <LoaderCircle size={13} class="text-accent animate-spin shrink-0" />
                          {:else if tone === "passed"}
                            <CheckCircle2 size={13} class="text-ok shrink-0" />
                          {:else}
                            <Clock size={13} class="text-textMuted shrink-0" />
                          {/if}
                          <span class="truncate font-medium">{job.name}</span>
                        </span>
                      </button>
                    </div>

                    {#if expanded}
                      <div class="pl-5 space-y-0.5">
                        {#if job.steps.length > 0}
                          {#each job.steps as step (step.number)}
                            {@const stepTone = classifyCheckTone(step.status, step.conclusion)}
                            {@const stepActive =
                              selectedJobId === job.id && selectedStepName === step.name}
                            <button
                              type="button"
                              class="ci-tree-item"
                              class:ci-tree-item-active={stepActive}
                              onclick={() => {
                                if (selectedJobId !== job.id) {
                                  selectJob(job);
                                }
                                selectStep(step.name);
                              }}
                              data-testid="ci-step-item"
                            >
                              <span class="flex items-center gap-1.5 min-w-0">
                                {#if stepTone === "failed"}
                                  <AlertCircle size={12} class="text-danger shrink-0" />
                                {:else if stepTone === "pending"}
                                  <LoaderCircle size={12} class="text-accent animate-spin shrink-0" />
                                {:else if stepTone === "passed"}
                                  <CheckCircle2 size={12} class="text-ok shrink-0" />
                                {:else}
                                  <Clock size={12} class="text-textMuted shrink-0" />
                                {/if}
                                <span class="truncate">{step.name}</span>
                              </span>
                              {#if formatStepDuration(step.started_at, step.completed_at)}
                                <span
                                  class="font-mono text-micro shrink-0 {stepTone === 'failed'
                                    ? 'text-danger'
                                    : 'text-textMuted'}"
                                >
                                  {formatStepDuration(step.started_at, step.completed_at)}
                                </span>
                              {/if}
                            </button>
                          {/each}
                        {:else if logReport && selectedJobId === job.id}
                          {#each logReport.steps as parsedStep (parsedStep.index)}
                            <button
                              type="button"
                              class="ci-tree-item"
                              class:ci-tree-item-active={selectedStepName === parsedStep.name}
                              onclick={() => selectStep(parsedStep.name)}
                              data-testid="ci-step-item"
                            >
                              <span class="flex items-center gap-1.5 min-w-0">
                                {#if parsedStep.error_count > 0}
                                  <AlertCircle size={12} class="text-danger shrink-0" />
                                {:else}
                                  <CheckCircle2 size={12} class="text-ok shrink-0" />
                                {/if}
                                <span class="truncate">{parsedStep.name}</span>
                              </span>
                              {#if parsedStep.error_count > 0}
                                <span class="font-mono text-micro text-danger shrink-0">
                                  {parsedStep.error_count} err
                                </span>
                              {/if}
                            </button>
                          {/each}
                        {/if}
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>
            {:else if mode === "pr" && selectedCheck && !selectedCheck.run_id}
              <div class="p-3 text-meta text-textMuted space-y-2">
                <p>This check is an external status context without GitHub Actions job logs.</p>
              </div>
            {:else}
              <div class="p-3 text-meta text-textMuted">No jobs available for this run.</div>
            {/if}
          </div>
        </aside>

        <!-- Right Pane: Toolbar + Virtualized Monospace Log Viewer -->
        <div class="ci-drawer-log-pane bg-background">
          <div class="ci-log-toolbar bg-surface">
            <div class="flex items-center gap-2 min-w-0">
              <div class="relative flex items-center">
                <Search
                  size={13}
                  class="text-textMuted absolute left-2 pointer-events-none"
                  aria-hidden="true"
                />
                <input
                  type="text"
                  bind:value={searchQuery}
                  placeholder="Search log lines…"
                  aria-label="Search log lines"
                  class="gp-field w-48 pl-7! pr-2! font-mono text-meta"
                  data-testid="ci-log-search"
                />
              </div>
              {#if searchQuery.trim()}
                <span class="font-mono text-micro text-textMuted tabular-nums shrink-0" data-testid="ci-search-count">
                  {matchIndices.length > 0 ? `${activeMatchIdx + 1} / ${matchIndices.length}` : "0 / 0"}
                </span>
                {#if matchIndices.length > 1}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    onclick={() => stepSearchMatch(-1)}
                    aria-label="Previous match"
                    title="Previous match"
                  >
                    <ChevronUp size={13} />
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn"
                    onclick={() => stepSearchMatch(1)}
                    aria-label="Next match"
                    title="Next match"
                  >
                    <ChevronDown size={13} />
                  </button>
                {/if}
              {/if}
            </div>

            <div class="flex items-center gap-2 shrink-0">
              {#if selectedLines.length > 0}
                <span class="gp-chip" data-tone="accent" data-testid="ci-selected-lines-chip">
                  <span>{selectedLines.length} {selectedLines.length === 1 ? "line" : "lines"} selected for agent</span>
                  <button
                    type="button"
                    class="ml-1 opacity-75 hover:opacity-100"
                    onclick={() => {
                      selectedLineNumbers = [];
                      anchorLineNumber = null;
                    }}
                    aria-label="Clear selected lines"
                    title="Clear selection"
                  >
                    <X size={11} />
                  </button>
                </span>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={errorLineNumbers.length === 0}
                onclick={() => jumpToError()}
                data-testid="ci-jump-first-error"
              >
                <ArrowDown size={12} class="text-danger" />
                <span>Jump to first error</span>
              </button>
            </div>
          </div>

          <div class="ci-log-viewport" data-testid="ci-log-viewer">
            {#if logLoading}
              <div class="p-4">
                <Skeleton variant="text" count={8} />
              </div>
            {:else if logError}
              <div class="p-4">
                <div class="gp-notice" data-tone="danger" role="alert">
                  <span class="flex-1 min-w-0">{logError}</span>
                  {#if activeRunId && selectedJobId}
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      onclick={() =>
                        void loadJobLog(
                          activeRunId,
                          selectedJobId!,
                          activeJob?.status.toLowerCase() === "completed",
                          true,
                        )}
                    >
                      Try again
                    </button>
                  {/if}
                </div>
              </div>
            {:else if flatLines.length === 0}
              <div class="p-6 text-meta text-textMuted">
                {#if mode === "pr" && selectedCheck && !selectedCheck.run_id}
                  No GitHub Actions log is attached to "{selectedCheck.name}". Use Open on GitHub to view details.
                {:else}
                  Select a job or step to inspect its logs.
                {/if}
              </div>
            {:else}
              {#if logReport?.truncated}
                <div class="gp-notice mx-3 mt-2" data-tone="warn" role="status">
                  Showing first {logReport.total_lines.toLocaleString()} lines of this job log.
                </div>
              {/if}
              <VirtualList
                items={flatLines}
                rowHeight={LOG_ROW_HEIGHT}
                contentWidth={true}
                bind:scrollTop={logScrollTop}
                key={(line) => line.line_number}
                class="flex-1 min-h-0 font-mono text-meta"
              >
                {#snippet row(line, _idx)}
                  {#if line}
                    {@const isSelected = selectedLineSet.has(line.line_number)}
                    {@const segments = splitSearchSegments(line.text, searchQuery)}
                    <div
                      class="ci-log-line"
                      class:ci-log-line-selected={isSelected}
                      class:ci-log-line-error={!isSelected && line.is_error}
                      class:ci-log-line-warning={!isSelected && !line.is_error && line.is_warning}
                      data-line-number={line.line_number}
                    >
                      <button
                        type="button"
                        class="ci-log-gutter tabular-nums"
                        class:text-accent={isSelected}
                        class:text-danger={!isSelected && line.is_error}
                        onclick={(e) => onLineClick(line.line_number, e)}
                        title="Click to select line, Shift+click for range"
                      >
                        {line.line_number}
                      </button>
                      <span class="ci-log-text select-text">
                        {#each segments as seg, segIdx (segIdx)}
                          {#if seg.match}
                            <mark class="ci-log-mark">{seg.text}</mark>
                          {:else}
                            {seg.text}
                          {/if}
                        {/each}
                      </span>
                    </div>
                  {/if}
                {/snippet}
              </VirtualList>
            {/if}
          </div>
        </div>
      </div>

      <!-- 3. Sticky Footer Bar -->
      <footer class="ci-drawer-footer bg-surface" data-testid="ci-drawer-footer">
        <div class="ci-footer-row">
          <div class="flex items-center gap-2 min-w-0">
            <span
              class="ci-session-dot shrink-0 {matchedRun ? 'bg-ok' : 'bg-textMuted'}"
              aria-hidden="true"
            ></span>
            <span class="text-meta text-textMuted truncate" data-testid="ci-footer-status">
              {#if matchedRun}
                Live session · {matchedRun.task_title} · Agent will receive {selectedStepName || "failing step"}{#if selectedLines.length > 0} and {selectedLines.length} selected {selectedLines.length === 1 ? "line" : "lines"}{/if}
              {:else}
                Agent handoff · {selectedLines.length > 0
                  ? `${selectedLines.length} selected ${selectedLines.length === 1 ? "line" : "lines"} ready`
                  : "Select log lines or send check summary"}
                {#if promptResult.truncated}
                  · bounded to 8 KB
                {/if}
              {/if}
            </span>
          </div>

          <div class="flex items-center gap-2 shrink-0 flex-wrap justify-end">
            <input
              type="text"
              bind:value={note}
              placeholder="Optional note for agent…"
              aria-label="Optional note for agent"
              class="gp-field w-44 text-meta"
              data-testid="ci-drawer-note"
            />
            <button
              type="button"
              class="gp-btn"
              data-variant={matchedRun ? undefined : "primary"}
              data-size="sm"
              disabled={sendingFallback}
              onclick={() => void sendFallback("terminal")}
              data-testid="ci-send-terminal"
            >
              <Terminal size={12} />
              <span>Send to terminal</span>
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={sendingFallback}
              onclick={() => void sendFallback("mavi")}
              data-testid="ci-send-mavi"
            >
              <span>Send to Mavi</span>
            </button>
          </div>
        </div>

        {#if matchedRun}
          <div class="ci-footer-workbench" data-testid="ci-workbench-send">
            <SendToAgent
              runId={matchedRun.id}
              taskTitle={matchedRun.task_title}
              signal={ciSignal}
              extraContext={sendToAgentContext}
              label="Send to live session"
            />
          </div>
        {/if}
      </footer>
    </div>
  </div>
{/if}

<style>
  .ci-drawer-root {
    position: fixed;
    inset: 0;
    display: flex;
    justify-content: flex-end;
  }

  .ci-drawer-scrim {
    position: absolute;
    inset: 0;
    border: 0;
    padding: 0;
    margin: 0;
    background: rgb(var(--c-bg) / 0.55);
    cursor: default;
  }

  .ci-drawer-panel {
    position: relative;
    width: min(74vw, 1140px);
    min-width: min(100vw, 680px);
    height: 100%;
    display: flex;
    flex-direction: column;
    border-left: 1px solid var(--gp-edge);
    box-shadow: var(--shadow-float);
    overflow: hidden;
  }

  .ci-drawer-header {
    height: 48px;
    padding: 0 16px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-shrink: 0;
    border-bottom: 1px solid var(--gp-edge);
  }

  .ci-drawer-body {
    flex: 1;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }

  .ci-drawer-tree {
    width: 32%;
    min-width: 220px;
    max-width: 340px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border-right: 1px solid var(--gp-edge);
  }

  .ci-tree-filters {
    padding: 8px 10px;
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
    border-bottom: 1px solid var(--gp-edge-soft);
  }

  .ci-tree-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 8px;
  }

  .ci-job-row {
    display: flex;
    align-items: center;
    gap: 2px;
  }

  .ci-tree-item {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 8px;
    border-radius: var(--gp-r-sm);
    border-left: 2px solid transparent;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
    text-align: left;
    cursor: pointer;
    background: transparent;
  }

  .ci-tree-item:hover {
    background: rgb(var(--c-surface) / 0.8);
    color: rgb(var(--c-text));
  }

  .ci-tree-item-active {
    background: rgb(var(--c-accent) / 0.14);
    border-left-color: rgb(var(--c-accent));
    color: rgb(var(--c-text));
  }

  .ci-drawer-log-pane {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .ci-log-toolbar {
    min-height: 40px;
    padding: 6px 12px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    flex-shrink: 0;
    border-bottom: 1px solid var(--gp-edge-soft);
  }

  .ci-log-viewport {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .ci-log-line {
    height: 22px;
    line-height: 22px;
    display: flex;
    align-items: baseline;
    padding: 0 12px 0 6px;
    border-left: 2px solid transparent;
    white-space: pre;
    color: rgb(var(--c-text-muted));
  }

  .ci-log-line:hover {
    background: rgb(var(--c-surface) / 0.5);
  }

  .ci-log-line-error {
    background: rgb(var(--c-danger) / 0.1);
    border-left-color: rgb(var(--c-danger));
    color: rgb(var(--c-danger));
  }

  .ci-log-line-warning {
    background: rgb(var(--c-warn) / 0.08);
    border-left-color: rgb(var(--c-warn));
  }

  .ci-log-line-selected {
    background: rgb(var(--c-accent) / 0.15);
    border-left-color: rgb(var(--c-accent));
    color: rgb(var(--c-text));
  }

  .ci-log-gutter {
    width: 44px;
    flex-shrink: 0;
    padding-right: 12px;
    text-align: right;
    color: rgb(var(--c-text-muted));
    background: transparent;
    border: 0;
    cursor: pointer;
    user-select: none;
    font: inherit;
  }

  .ci-log-text {
    white-space: pre;
  }

  .ci-log-mark {
    background: rgb(var(--c-accent) / 0.3);
    color: rgb(var(--c-text));
    border-radius: var(--gp-r-xs, 2px);
    padding: 0 2px;
  }

  .ci-drawer-footer {
    padding: 10px 16px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex-shrink: 0;
    border-top: 1px solid var(--gp-edge);
  }

  .ci-footer-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }

  .ci-session-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
  }

  .ci-footer-workbench {
    display: flex;
    flex-direction: column;
  }
</style>
