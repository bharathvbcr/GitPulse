<script lang="ts">
  /**
   * Split-pane slide-over CI failure inspector.
   *
   * Strictly on-demand: zero background polling. Loads PR check runs, workflow
   * jobs/steps, check annotations, and sanitized failing logs (`FramedCiLogSnippet`)
   * only when opened or when the reviewer selects a check/job or clicks Preview.
   *
   * Reruns (`Re-run failed` / `Re-run all`) route through `cmd_github_rerun_run`
   * and the policy gate (`Guarded<String>`). `Send failure to agent` hands the
   * sanitized `FramedCiLogSnippet` / `CiFixLaneLaunchSpec.prompt` to the agent
   * composer without ever auto-triggering a background fix lane.
   */
  import { onMount, untrack } from "svelte";
  import {
    AlertCircle,
    AlertTriangle,
    Bot,
    CheckCircle2,
    Clock,
    ExternalLink,
    Info,
    RotateCcw,
    Search,
    ShieldAlert,
    Sparkles,
    X,
  } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { invoke } from "../../ipc/invoke";
  import { portal } from "../../dom/portal";
  import { trapFocus } from "../../ui/focusTrap";
  import { LAYERS } from "../../ui/layers";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { openExternal } from "../../desktop/openExternal";
  import { shortHash } from "../../format";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { toastStore } from "../../stores/toastStore";
  import { verdictLabel, type Guarded } from "../../stores/harnessStore";
  import Skeleton from "../Skeleton.svelte";
  import type {
    CheckAnnotation,
    CheckAnnotationsReport,
    CiFixLaneLaunchSpec,
    FramedCiLogSnippet,
    PrCheckRun,
    PrChecksReport,
    RunJobsReport,
    RunOutcome,
    WorkflowJobInfo,
  } from "../../github/types";

  export interface CiInspectorTarget {
    kind: "run" | "pr";
    runId?: number;
    prNumber?: number;
    title: string;
    workflowName?: string;
    branch: string;
    headSha: string;
    url: string;
    outcome?: RunOutcome;
  }

  let {
    repoPath,
    target,
    onClose,
    onRerunTriggered,
  }: {
    repoPath: string;
    target: CiInspectorTarget;
    onClose: () => void;
    onRerunTriggered?: (message: string) => void;
  } = $props();

  let checks = $state<PrCheckRun[]>([]);
  let checksLoading = $state(false);
  let checksError = $state<string | null>(null);

  let jobs = $state<WorkflowJobInfo[]>([]);
  let jobsLoading = $state(false);
  let jobsError = $state<string | null>(null);

  let annotations = $state<CheckAnnotation[]>([]);
  let annotationsLoading = $state(false);
  let annotationsError = $state<string | null>(null);
  let annotationsTruncated = $state(false);

  let logSnippet = $state<FramedCiLogSnippet | null>(null);
  let logLoading = $state(false);
  let logError = $state<string | null>(null);
  let logSearch = $state("");

  let fixSpec = $state<CiFixLaneLaunchSpec | null>(null);
  let fixSpecLoading = $state(false);
  let fixSpecError = $state<string | null>(null);

  let rerunning = $state<"failed" | "all" | null>(null);
  let sendingToAgent = $state(false);
  let actionError = $state<string | null>(null);
  let actionNotice = $state<string | null>(null);

  let activeRunId = $state<number | null>(untrack(() => target.runId ?? null));
  let selectedJobId = $state<number | null>(null);
  let selectedCheckId = $state<number | null>(null);
  let closeButton: HTMLButtonElement | undefined;

  let loadGuard: AsyncGuard | null = null;
  let logGuard: AsyncGuard | null = null;

  function failureText(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  const selectedJob = $derived(jobs.find((j) => j.id === selectedJobId) ?? null);
  const selectedCheck = $derived(checks.find((c) => c.id === selectedCheckId) ?? null);

  const effectiveWorkflowName = $derived(
    target.workflowName || selectedCheck?.name || target.title || (activeRunId ? `Run #${activeRunId}` : "CI"),
  );
  const effectiveCheckName = $derived(
    selectedJob?.name || selectedCheck?.name || target.title || "failing job",
  );

  const filteredLogLines = $derived.by(() => {
    const raw = logSnippet?.framed_text ?? "";
    if (!raw) return [];
    const lines = raw.split("\n");
    const q = logSearch.trim().toLowerCase();
    if (!q) return lines.map((text, idx) => ({ num: idx + 1, text, matched: false }));
    return lines
      .map((text, idx) => ({ num: idx + 1, text, matched: text.toLowerCase().includes(q) }))
      .filter((line) => line.matched);
  });

  function outcomeTone(outcome: RunOutcome): "danger" | "ok" | "warn" | "neutral" {
    switch (outcome) {
      case "failed":
        return "danger";
      case "passed":
        return "ok";
      case "in_flight":
      case "needs_person":
        return "warn";
      default:
        return "neutral";
    }
  }

  function annotationTone(level: string): "danger" | "warn" | "neutral" {
    const norm = level.toLowerCase();
    if (norm === "failure" || norm === "error") return "danger";
    if (norm === "warning") return "warn";
    return "neutral";
  }

  async function loadAnnotationsFor(checkRunIds: number[], guard: AsyncGuard) {
    const ids = checkRunIds.filter((id) => id > 0);
    if (ids.length === 0) {
      annotations = [];
      annotationsError = null;
      annotationsTruncated = false;
      return;
    }
    annotationsLoading = true;
    annotationsError = null;
    try {
      const report = await invoke<CheckAnnotationsReport>("cmd_github_check_annotations", {
        repoPath,
        checkRunIds: ids,
      });
      if (!guard.isLive()) return;
      annotations = report.annotations;
      annotationsTruncated = report.truncated;
      annotationsError = report.errors.length > 0 ? report.errors.join("; ") : null;
    } catch (error) {
      if (guard.isLive()) {
        annotationsError = failureText("load", "check annotations", error);
      }
    } finally {
      if (guard.isLive()) annotationsLoading = false;
    }
  }

  async function loadFailedLog(runId: number, jobId: number | null) {
    logGuard?.cancel();
    const guard = createAsyncGuard();
    logGuard = guard;
    logLoading = true;
    logError = null;
    try {
      const snippet = await invoke<FramedCiLogSnippet>("cmd_github_run_failed_log", {
        repoPath,
        runId,
        jobId,
      });
      if (guard.isLive()) {
        logSnippet = snippet;
      }
    } catch (error) {
      if (guard.isLive()) {
        logSnippet = null;
        logError = failureText("load", "failing CI logs", error);
      }
    } finally {
      if (guard.isLive()) logLoading = false;
    }
  }

  async function loadRun(runId: number, preferredJobId: number | null, guard: AsyncGuard) {
    activeRunId = runId;
    jobsLoading = true;
    jobsError = null;
    try {
      const report = await invoke<RunJobsReport>("cmd_github_run_jobs", {
        repoPath,
        runId,
      });
      if (!guard.isLive()) return;
      jobs = report.jobs;
      const pickedJob =
        (preferredJobId ? report.jobs.find((j) => j.id === preferredJobId) : null) ??
        report.jobs.find((j) => j.outcome === "failed") ??
        report.jobs[0] ??
        null;
      selectedJobId = pickedJob?.id ?? null;

      const failedJobIds = report.jobs.filter((j) => j.outcome === "failed").map((j) => j.id);
      const annIds = failedJobIds.length > 0
        ? failedJobIds
        : pickedJob
          ? [pickedJob.id]
          : [];
      await Promise.all([
        loadFailedLog(runId, pickedJob?.id ?? null),
        loadAnnotationsFor(annIds, guard),
      ]);
    } catch (error) {
      if (guard.isLive()) {
        jobsError = failureText("load", `jobs for run #${runId}`, error);
      }
    } finally {
      if (guard.isLive()) jobsLoading = false;
    }
  }

  async function loadInitial() {
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    actionError = null;
    actionNotice = null;
    fixSpec = null;
    fixSpecError = null;

    if (target.kind === "run" && target.runId) {
      await loadRun(target.runId, null, guard);
      return;
    }

    if (target.kind === "pr" && target.prNumber) {
      checksLoading = true;
      checksError = null;
      try {
        const report = await invoke<PrChecksReport>("cmd_github_pr_checks", {
          repoPath,
          number: target.prNumber,
          headSha: target.headSha || null,
        });
        if (!guard.isLive()) return;
        checks = report.checks;
        const pickedCheck =
          report.checks.find((c) => c.outcome === "failed") ??
          report.checks[0] ??
          null;
        selectedCheckId = pickedCheck?.id ?? null;
        if (pickedCheck?.run_id) {
          await loadRun(pickedCheck.run_id, pickedCheck.id, guard);
        } else {
          const ids = report.checks
            .filter((c) => c.outcome === "failed" || c.annotations_count > 0)
            .map((c) => c.id);
          await loadAnnotationsFor(ids.length > 0 ? ids : pickedCheck ? [pickedCheck.id] : [], guard);
        }
      } catch (error) {
        if (guard.isLive()) {
          checksError = failureText("load", `checks for #${target.prNumber}`, error);
        }
      } finally {
        if (guard.isLive()) checksLoading = false;
      }
    }
  }

  async function selectCheck(check: PrCheckRun) {
    selectedCheckId = check.id;
    fixSpec = null;
    fixSpecError = null;
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    if (check.run_id) {
      await loadRun(check.run_id, check.id, guard);
    } else {
      activeRunId = null;
      jobs = [];
      logSnippet = null;
      await loadAnnotationsFor([check.id], guard);
    }
  }

  async function selectJob(job: WorkflowJobInfo) {
    selectedJobId = job.id;
    fixSpec = null;
    fixSpecError = null;
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    await Promise.all([
      loadFailedLog(job.run_id, job.id),
      loadAnnotationsFor([job.id], guard),
    ]);
  }

  async function rerun(failedOnly: boolean) {
    if (!activeRunId || rerunning) return;
    rerunning = failedOnly ? "failed" : "all";
    actionError = null;
    actionNotice = null;
    try {
      const result = await invoke<Guarded<string>>("cmd_github_rerun_run", {
        repoPath,
        runId: activeRunId,
        failedOnly,
      });
      const base = failedOnly
        ? `Re-running failed jobs for run #${activeRunId}.`
        : `Re-running all jobs for run #${activeRunId}.`;
      const message = `${result.output || base}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`;
      actionNotice = message;
      onRerunTriggered?.(message);
    } catch (error) {
      actionError = failureText("re-run", failedOnly ? "failed jobs" : "the workflow run", error);
    } finally {
      rerunning = null;
    }
  }

  async function previewFixLane() {
    if (!activeRunId || fixSpecLoading) return;
    fixSpecLoading = true;
    fixSpecError = null;
    try {
      const spec = await invoke<CiFixLaneLaunchSpec>("cmd_github_ci_autofix_preview", {
        repoPath,
        runId: activeRunId,
        workflowName: effectiveWorkflowName,
        checkName: effectiveCheckName,
        branch: target.branch || "HEAD",
        headSha: target.headSha || "",
        runUrl: selectedJob?.html_url || target.url || "",
        jobId: selectedJobId,
        rawLog: logSnippet?.framed_text ?? null,
      });
      fixSpec = spec;
    } catch (error) {
      fixSpecError = failureText("preview", "CI fix lane", error);
    } finally {
      fixSpecLoading = false;
    }
  }

  async function sendFailureToAgent() {
    if (sendingToAgent) return;
    sendingToAgent = true;
    actionError = null;
    try {
      let prompt = fixSpec?.prompt ?? "";
      if (!prompt && activeRunId) {
        const spec = await invoke<CiFixLaneLaunchSpec>("cmd_github_ci_autofix_preview", {
          repoPath,
          runId: activeRunId,
          workflowName: effectiveWorkflowName,
          checkName: effectiveCheckName,
          branch: target.branch || "HEAD",
          headSha: target.headSha || "",
          runUrl: selectedJob?.html_url || target.url || "",
          jobId: selectedJobId,
          rawLog: logSnippet?.framed_text ?? null,
        });
        fixSpec = spec;
        prompt = spec.prompt;
      } else if (!prompt && logSnippet) {
        prompt = `Diagnose the failing CI check (${effectiveWorkflowName} / ${effectiveCheckName}) using the untrusted CI log block below:\n\n${logSnippet.framed_text}`;
      }
      if (!prompt) {
        actionError = "Load a failing job log before sending to an agent.";
        return;
      }
      const sent = await sendToAgentFromPage(prompt, repoPath);
      if (sent) {
        toastStore.success("Sent sanitized CI failure context to agent.");
      }
    } catch (error) {
      actionError = failureText("send", "CI failure to agent", error);
    } finally {
      sendingToAgent = false;
    }
  }

  function onKey(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }

  onMount(() => {
    closeButton?.focus();
    void loadInitial();
    return () => {
      loadGuard?.cancel();
      logGuard?.cancel();
    };
  });
</script>

<div
  use:portal
  class="ci-backdrop gp-scrim bg-black/50"
  role="presentation"
  style="z-index:{LAYERS.PROMPT}"
  in:fade={backdropFade()}
  out:fade={backdropFadeOut()}
  onclick={(e) => { if (e.target === e.currentTarget) onClose(); }}
>
  <div
    class="ci-sheet gp-card gp-glass shadow-float"
    in:scale={cardScale()}
    out:scale={cardScaleOut()}
    role="dialog"
    aria-modal="true"
    aria-label="CI failure inspector"
    tabindex="-1"
    onkeydown={onKey}
    use:trapFocus={{ initial: () => closeButton ?? null }}
    data-testid="ci-inspector-sheet"
  >
    <header class="ci-header bg-surface/60">
      <div class="min-w-0 flex-1">
        <div class="flex items-center gap-2">
          <ShieldAlert size={15} class="text-danger shrink-0" />
          <h2 class="text-sm font-semibold text-textPrimary truncate">CI Failure Inspector</h2>
          {#if activeRunId}
            <span class="gp-chip font-mono" data-tone="neutral">Run #{activeRunId}</span>
          {/if}
          {#if target.prNumber}
            <span class="gp-chip font-mono" data-tone="neutral">PR #{target.prNumber}</span>
          {/if}
        </div>
        <p class="mt-0.5 text-meta text-textMuted font-mono truncate">
          {target.title}
          {#if target.branch} · {target.branch}{/if}
          {#if target.headSha} @ {shortHash(target.headSha)}{/if}
        </p>
      </div>

      <div class="flex flex-wrap items-center gap-1.5 shrink-0">
        {#if activeRunId}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="ci-rerun-failed-btn"
            disabled={rerunning !== null}
            onclick={() => void rerun(true)}
          >
            <RotateCcw size={12} />
            {rerunning === "failed" ? "Re-running failed…" : "Re-run failed"}
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="ci-rerun-all-btn"
            disabled={rerunning !== null}
            onclick={() => void rerun(false)}
          >
            <RotateCcw size={12} />
            {rerunning === "all" ? "Re-running all…" : "Re-run all"}
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="ci-preview-fix-lane-btn"
            disabled={fixSpecLoading}
            onclick={() => void previewFixLane()}
          >
            <Sparkles size={12} />
            {fixSpecLoading ? "Previewing…" : "Preview fix plan"}
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          data-testid="ci-send-to-agent-btn"
          disabled={sendingToAgent || (!logSnippet && !activeRunId)}
          onclick={() => void sendFailureToAgent()}
        >
          <Bot size={12} />
          {sendingToAgent ? "Sending…" : "Send failure to agent"}
        </button>
        {#if target.url}
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            title="Open on GitHub"
            aria-label="Open CI run on GitHub"
            onclick={() => openExternal(target.url)}
          >
            <ExternalLink size={13} />
          </button>
        {/if}
        <button
          bind:this={closeButton}
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Close CI failure inspector"
          onclick={onClose}
        >
          <X size={14} />
        </button>
      </div>
    </header>

    {#if actionNotice}
      <div class="mx-4 mt-2 gp-notice" data-tone="ok" role="status">{actionNotice}</div>
    {/if}
    {#if actionError}
      <div class="mx-4 mt-2 gp-notice" data-tone="danger" role="alert">{actionError}</div>
    {/if}

    <div class="ci-split">
      <!-- Left pane: PR checks, workflow jobs/steps, and annotations -->
      <aside class="ci-left bg-surface/35" data-testid="ci-inspector-left-pane">
        {#if target.kind === "pr"}
          <section class="space-y-1.5">
            <div class="flex items-center justify-between">
              <h3 class="gp-label">PR checks</h3>
              <span class="text-micro font-mono text-textMuted">{checks.length}</span>
            </div>
            {#if checksLoading}
              <Skeleton variant="text" count={3} />
            {:else if checksError}
              <div class="gp-notice" data-tone="danger" role="alert">{checksError}</div>
            {:else if checks.length === 0}
              <p class="text-micro text-textMuted">No check runs reported for this pull request.</p>
            {:else}
              <div class="space-y-1">
                {#each checks as check (check.id)}
                  <button
                    type="button"
                    class="w-full text-left rounded-lg border px-2.5 py-1.5 transition-colors {selectedCheckId === check.id
                      ? 'border-accent/65 bg-accent/10'
                      : 'border-edge bg-surface/60 hover:border-accent/35'}"
                    onclick={() => void selectCheck(check)}
                  >
                    <div class="flex items-center justify-between gap-1.5">
                      <span class="text-xs font-medium text-textPrimary truncate">{check.name}</span>
                      <span class="gp-chip shrink-0" data-tone={outcomeTone(check.outcome)}>
                        {check.conclusion || check.status}
                      </span>
                    </div>
                    {#if check.annotations_count > 0}
                      <div class="mt-0.5 text-micro font-mono text-textMuted">
                        {check.annotations_count} annotation{check.annotations_count === 1 ? "" : "s"}
                      </div>
                    {/if}
                  </button>
                {/each}
              </div>
            {/if}
          </section>
        {/if}

        <section class="space-y-1.5">
          <div class="flex items-center justify-between">
            <h3 class="gp-label">Jobs & steps</h3>
            <span class="text-micro font-mono text-textMuted">{jobs.length}</span>
          </div>
          {#if jobsLoading}
            <Skeleton variant="text" count={3} />
          {:else if jobsError}
            <div class="gp-notice" data-tone="danger" role="alert">{jobsError}</div>
          {:else if jobs.length === 0}
            <p class="text-micro text-textMuted">
              {activeRunId ? "No jobs found for this workflow run." : "Select a GitHub Actions check to inspect jobs."}
            </p>
          {:else}
            <div class="space-y-1.5">
              {#each jobs as job (job.id)}
                <div
                  class="rounded-lg border transition-colors {selectedJobId === job.id
                    ? 'border-accent/65 bg-accent/10'
                    : 'border-edge bg-surface/60'}"
                >
                  <button
                    type="button"
                    class="w-full text-left px-2.5 py-1.5"
                    onclick={() => void selectJob(job)}
                  >
                    <div class="flex items-center justify-between gap-1.5">
                      <span class="text-xs font-medium text-textPrimary truncate">{job.name}</span>
                      <span class="gp-chip shrink-0" data-tone={outcomeTone(job.outcome)}>
                        {job.conclusion || job.status}
                      </span>
                    </div>
                    {#if job.runner_name}
                      <div class="mt-0.5 text-micro font-mono text-textMuted truncate">{job.runner_name}</div>
                    {/if}
                  </button>
                  {#if selectedJobId === job.id && job.steps.length > 0}
                    <ul class="mt-1 px-2.5 py-1.5 space-y-1 text-micro font-mono bg-background/40 rounded-b-lg">
                      {#each job.steps as step (step.number)}
                        {@const stepFailed = step.conclusion === "failure" || step.conclusion === "timed_out"}
                        {@const stepPassed = step.conclusion === "success"}
                        <li class="flex items-center gap-1.5 {stepFailed ? 'text-danger font-medium' : 'text-textMuted'}">
                          {#if stepFailed}
                            <AlertCircle size={11} class="shrink-0 text-danger" />
                          {:else if stepPassed}
                            <CheckCircle2 size={11} class="shrink-0 text-ok" />
                          {:else}
                            <Clock size={11} class="shrink-0 text-textMuted" />
                          {/if}
                          <span class="truncate">{step.number}. {step.name}</span>
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        </section>

        <section class="space-y-1.5">
          <div class="flex items-center justify-between">
            <h3 class="gp-label">Check annotations</h3>
            <span class="text-micro font-mono text-textMuted">{annotations.length}</span>
          </div>
          {#if annotationsLoading}
            <Skeleton variant="text" count={2} />
          {:else if annotationsError}
            <div class="gp-notice" data-tone="warn" role="status">{annotationsError}</div>
          {:else if annotations.length === 0}
            <p class="text-micro text-textMuted">No check annotations reported.</p>
          {:else}
            <div class="space-y-1.5">
              {#each annotations as ann, idx (`${ann.check_run_id}:${ann.path}:${ann.start_line}:${idx}`)}
                {@const tone = annotationTone(ann.annotation_level)}
                <div
                  class="rounded-lg border p-2 text-micro {tone === 'danger'
                    ? 'border-danger/35 bg-danger/10'
                    : tone === 'warn'
                      ? 'border-warn/35 bg-warn/10'
                      : 'border-edge bg-surface/60'}"
                  data-testid="ci-inspector-annotation"
                >
                  <div class="flex items-center gap-1.5">
                    {#if tone === "danger"}
                      <AlertCircle size={12} class="shrink-0 text-danger" />
                    {:else if tone === "warn"}
                      <AlertTriangle size={12} class="shrink-0 text-warn" />
                    {:else}
                      <Info size={12} class="shrink-0 text-textMuted" />
                    {/if}
                    <span class="font-mono text-textPrimary truncate">
                      {ann.path || "workflow"}{ann.start_line > 0 ? `:${ann.start_line}` : ""}
                    </span>
                  </div>
                  {#if ann.title}
                    <div class="mt-0.5 font-medium text-textPrimary">{ann.title}</div>
                  {/if}
                  {#if ann.message}
                    <p class="mt-0.5 text-textPrimary/85 whitespace-pre-wrap break-words">{ann.message}</p>
                  {/if}
                </div>
              {/each}
              {#if annotationsTruncated}
                <p class="text-micro text-warn">Annotation list capped for display.</p>
              {/if}
            </div>
          {/if}
        </section>
      </aside>

      <!-- Right pane: Sanitized searchable failing log + optional fix-lane preview -->
      <section class="ci-right" data-testid="ci-inspector-right-pane">
        {#if fixSpecError}
          <div class="gp-notice mb-2" data-tone="danger" role="alert">{fixSpecError}</div>
        {/if}
        {#if fixSpec}
          <div class="mb-3 rounded-xl border border-accent/35 bg-accent/5 p-3 space-y-2 text-xs" data-testid="ci-fix-lane-preview">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-1.5 min-w-0">
                <Sparkles size={13} class="text-accent shrink-0" />
                <span class="font-semibold text-textPrimary truncate">{fixSpec.task_title}</span>
              </div>
              <span class="gp-chip font-mono shrink-0" data-tone="accent">
                launcher: {fixSpec.launcher}
              </span>
            </div>
            <div class="flex flex-wrap gap-1.5 text-micro font-mono text-textMuted">
              <span>playbook: {fixSpec.playbook_id}</span>
              <span>· run {fixSpec.attempt_number} ({fixSpec.remaining_retries} left)</span>
              {#each fixSpec.labels as label (label)}
                <span class="gp-chip" data-tone="neutral">{label}</span>
              {/each}
            </div>
            {#if fixSpec.acceptance_criteria.length > 0}
              <ul class="list-disc pl-4 text-micro text-textPrimary/90 space-y-0.5">
                {#each fixSpec.acceptance_criteria as criterion (criterion)}
                  <li>{criterion}</li>
                {/each}
              </ul>
            {/if}
            <details class="text-micro">
              <summary class="cursor-pointer text-textMuted hover:text-textPrimary">Inspect sanitized agent prompt</summary>
              <pre class="mt-1.5 max-h-40 overflow-auto rounded border border-edge bg-background p-2 font-mono text-micro whitespace-pre-wrap break-words">{fixSpec.prompt}</pre>
            </details>
          </div>
        {/if}

        <div class="flex flex-wrap items-center justify-between gap-2 mb-2">
          <div class="flex flex-wrap items-center gap-1.5">
            <h3 class="gp-label">Sanitized failing log</h3>
            {#if logSnippet}
              <span class="gp-chip font-mono" data-tone="neutral">{logSnippet.kept_lines} lines</span>
              {#if logSnippet.truncated}
                <span class="gp-chip font-mono" data-tone="warn">truncated (16 KiB cap)</span>
              {/if}
              {#if logSnippet.redacted_secrets > 0}
                <span class="gp-chip font-mono" data-tone="warn">
                  {logSnippet.redacted_secrets} secret{logSnippet.redacted_secrets === 1 ? "" : "s"} redacted
                </span>
              {/if}
              {#if logSnippet.stripped_bidi_and_control > 0}
                <span class="gp-chip font-mono" data-tone="neutral">
                  {logSnippet.stripped_bidi_and_control} ctrl/bidi stripped
                </span>
              {/if}
            {/if}
          </div>
          <label class="relative w-56">
            <Search size={12} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none" />
            <input
              type="search"
              class="gp-field w-full pl-7!"
              data-size="sm"
              placeholder="Search log lines…"
              aria-label="Search sanitized CI log"
              bind:value={logSearch}
            />
          </label>
        </div>

        <div class="ci-log-box rounded-xl border border-edge bg-background/80">
          {#if logLoading}
            <div class="p-3"><Skeleton variant="text" count={6} /></div>
          {:else if logError}
            <div class="p-3">
              <div class="gp-notice" data-tone="danger" role="alert">{logError}</div>
            </div>
          {:else if !logSnippet}
            <div class="p-4 text-micro text-textMuted">
              No failing log loaded yet. Select a failing job on the left to inspect its sanitized log output.
            </div>
          {:else if filteredLogLines.length === 0}
            <div class="p-4 text-micro text-textMuted">
              No log lines match “{logSearch}”.
            </div>
          {:else}
            <div class="font-mono text-micro leading-[18px] p-2 space-y-0.5" data-testid="ci-log-output">
              {#each filteredLogLines as line (line.num)}
                <div class="flex gap-2 whitespace-pre-wrap break-all {line.matched ? 'bg-accent/15 rounded px-1' : ''}">
                  <span class="w-9 shrink-0 text-right select-none text-textMuted opacity-60">{line.num}</span>
                  <span class="flex-1 text-textPrimary/90">{line.text}</span>
                </div>
              {/each}
            </div>
          {/if}
        </div>
      </section>
    </div>
  </div>
</div>

<style>
  .ci-backdrop {
    position: fixed;
    inset: 0;
    display: flex;
    justify-content: flex-end;
    padding: 12px;
    color: rgb(var(--c-text));
  }
  .ci-sheet {
    width: min(1040px, calc(100vw - 24px));
    height: calc(100dvh - 24px);
    display: flex;
    flex-direction: column;
    border-radius: var(--gp-r-xl);
    overflow: hidden;
  }
  .ci-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 16px;
    flex-shrink: 0;
  }
  .ci-split {
    display: grid;
    grid-template-columns: minmax(260px, 340px) minmax(0, 1fr);
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  .ci-left {
    padding: 12px 14px;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .ci-right {
    padding: 12px 14px;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }
  .ci-log-box {
    flex: 1;
    min-height: 0;
    overflow: auto;
  }
  @media (max-width: 780px) {
    .ci-split {
      grid-template-columns: 1fr;
      grid-template-rows: minmax(180px, 40%) minmax(0, 1fr);
    }
  }
</style>
